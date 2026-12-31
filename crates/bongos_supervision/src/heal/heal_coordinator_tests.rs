//! The heal coordinator with fake seams, a fake state store and an injected clock.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bongos_supervision_model::alert::{ALERT_SCHEMA, AlertLine};
use bongos_supervision_model::bounds::{
    AppHeal, EffectiveHeal, HealBounds, HealLimits, ProjectHeal, effective,
};
use bongos_supervision_model::heal::{
    HealLogRow, OVERRUN_PREFIX, OverrunStop, PAUSED_KEY, QueueItem, Streak, count_key, log_key,
    queue_key, streak_key,
};
use bongos_supervision_model::router::{AlertRow, AlertState, RoutedTo, alert_key};
use bongos_supervision_model::snapshot::Timestamp;
use bongos_supervision_model::watchers::{Severity, Target, To};
use bongos_work_model::Author;
use bongos_workflow::StartRequest;
use bongos_workflow_model::StopOptions;

use bongos_hosted_model::healing::{HealBegin, HealBudget, HealClaim, StopFacts};

use crate::core::heal_error::HealError;
use crate::core::heal_store::{HEAL_NAMESPACE, HealOp, HealStore, json_of, json_value};
use crate::core::rerun::{HealRerunEngine, HealRoll, RerunCommit, RetryRefusal};
use crate::core::run_facts::RunFactsSource;
use crate::heal::heal_coordinator::{BUDGET_PREFIX, Coordinator, CoordinatorSeams, Outcome};
use crate::heal::heal_landing_tests::FakeLanding;
use crate::heal::heal_seams::{
    HealBoundsSource, HealBudgets, JobHeals, NoDefinitionEdit, OverrunFiring, OverrunSeams,
    OverrunStops, RunFacts, SharedHealBudget, StallStops, WouldHeal,
};
use crate::heal::heal_starter::{HealEngine, HealWorkingCopies};
use crate::router::router_seams::{EnvironmentSink, InboxAlert, InboxSink};
use crate::router::router_store::SUPERVISION_NAMESPACE;
use bongos_lanes::{LANE_PREFIX, LANES_NAMESPACE};
use bongos_lanes_model::LaneRecord;

pub(crate) const NOW: Timestamp = 1_800_000_000_000;
pub(crate) const PROJECT: &str = "p1";

#[derive(Default)]
pub(crate) struct FakeStore {
    rows: Mutex<BTreeMap<(String, String), toml::Value>>,
    commits: Mutex<usize>,
    /// When set, every commit fails with this text.
    fail_commits: Mutex<Option<String>>,
}

impl HealStore for FakeStore {
    fn scan(&self, namespace: &str, prefix: &str) -> Result<Vec<(String, toml::Value)>, HealError> {
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .filter(|((ns, key), _)| ns == namespace && key.starts_with(prefix))
            .map(|((_, key), value)| (key.clone(), value.clone()))
            .collect())
    }

    /// All of `ops` or none, like the writer's transaction; a lane's job commit is checked as
    /// the lanes' own store checks it.
    fn commit(&self, ops: &[HealOp]) -> Result<(), HealError> {
        *self.commits.lock().unwrap() += 1;
        if let Some(text) = self.fail_commits.lock().unwrap().clone() {
            return Err(HealError::Failed(anyhow::anyhow!(text)));
        }
        let mut rows = self.rows.lock().unwrap();
        let mut next = rows.clone();
        for op in ops {
            match op {
                HealOp::Put {
                    namespace,
                    key,
                    value,
                } => {
                    next.insert((namespace.to_string(), key.clone()), value.clone());
                }
                HealOp::Delete { namespace, key } => {
                    next.remove(&(namespace.to_string(), key.clone()));
                }
                HealOp::SetJobCommit { lane, run, commit } => {
                    let at = (LANES_NAMESPACE.to_string(), format!("{LANE_PREFIX}{lane}"));
                    let mut record: LaneRecord = next
                        .get(&at)
                        .cloned()
                        .ok_or_else(|| {
                            HealError::Failed(anyhow::anyhow!("lane {lane} has no record"))
                        })?
                        .try_into()
                        .map_err(|error| HealError::Failed(anyhow::anyhow!("{error}")))?;
                    let job = record.job.as_mut().ok_or_else(|| {
                        HealError::Failed(anyhow::anyhow!("lane {lane} runs no job"))
                    })?;
                    if job.run_id != *run {
                        return Err(HealError::Failed(anyhow::anyhow!(
                            "lane {lane} runs the job of run {}, not of run {run}",
                            job.run_id
                        )));
                    }
                    job.definition_commit = Some(commit.clone());
                    next.insert(at, toml::Value::try_from(&record).unwrap());
                }
            }
        }
        *rows = next;
        Ok(())
    }
}

impl FakeStore {
    /// Writes the lanes' record of `lane`.
    pub(crate) fn put_lane(&self, record: &LaneRecord) {
        self.rows.lock().unwrap().insert(
            (
                LANES_NAMESPACE.to_string(),
                format!("{LANE_PREFIX}{}", record.id()),
            ),
            toml::Value::try_from(record).unwrap(),
        );
    }

    /// The lanes' record of `lane`.
    pub(crate) fn lane(&self, lane: &str) -> Option<LaneRecord> {
        self.get(LANES_NAMESPACE, &format!("{LANE_PREFIX}{lane}"))?
            .try_into()
            .ok()
    }

    pub(crate) fn get(&self, namespace: &str, key: &str) -> Option<toml::Value> {
        self.rows
            .lock()
            .unwrap()
            .get(&(namespace.to_string(), key.to_string()))
            .cloned()
    }

    pub(crate) fn json(&self, namespace: &str, key: &str) -> Option<String> {
        self.get(namespace, key)
            .and_then(|value| json_of(&value).map(str::to_string))
    }

    pub(crate) fn count(&self, job: &str) -> Option<i64> {
        self.get(HEAL_NAMESPACE, &count_key(job))?
            .get("n")?
            .as_integer()
    }

    pub(crate) fn put_alert(&self, row: &AlertRow) {
        self.rows.lock().unwrap().insert(
            (SUPERVISION_NAMESPACE.to_string(), alert_key(row.line.seq)),
            json_value(row.to_json()),
        );
    }

    pub(crate) fn alert(&self, seq: u64) -> AlertRow {
        AlertRow::from_json(&self.json(SUPERVISION_NAMESPACE, &alert_key(seq)).unwrap()).unwrap()
    }
}

#[derive(Default)]
pub(crate) struct Runs(pub(crate) Mutex<BTreeMap<String, RunFacts>>);

impl RunFactsSource for Runs {
    fn facts(&self, _project: &str, run_id: &str) -> Option<RunFacts> {
        self.0.lock().unwrap().get(run_id).cloned()
    }
}

pub(crate) struct Bounds {
    enabled: Mutex<bool>,
    max_per_job: Mutex<u32>,
    pub(crate) same_key_limit: Mutex<u32>,
    pub(crate) rerun: Mutex<bool>,
    pub(crate) timeout_minutes: Mutex<u32>,
    pub(crate) notes_max_lines: Mutex<Option<u32>>,
    /// `heal.overrun_cancel` (the app layer).
    pub(crate) overrun_cancel: Mutex<bool>,
}

impl HealBoundsSource for Bounds {
    fn effective(&self, _project: &str, workflow: &str) -> EffectiveHeal {
        effective(
            None,
            workflow,
            &ProjectHeal::default(),
            &AppHeal {
                bounds: HealBounds {
                    enabled: Some(*self.enabled.lock().unwrap()),
                    max_per_job: Some(*self.max_per_job.lock().unwrap()),
                    same_key_limit: Some(*self.same_key_limit.lock().unwrap()),
                    rerun: Some(*self.rerun.lock().unwrap()),
                    timeout_minutes: Some(*self.timeout_minutes.lock().unwrap()),
                    ..HealBounds::default()
                },
                limits: HealLimits {
                    notes_max_lines: *self.notes_max_lines.lock().unwrap(),
                    overrun_cancel: Some(*self.overrun_cancel.lock().unwrap()),
                    ..HealLimits::default()
                },
            },
        )
    }
}

#[derive(Default)]
pub(crate) struct Recorder {
    environment: Mutex<Vec<String>>,
    pub(crate) inbox: Mutex<Vec<InboxAlert>>,
    stalls: Mutex<Vec<(String, String)>>,
    heals: Mutex<Vec<(String, u32)>>,
    /// What the engine and the working copies were told, in order, as readable lines.
    pub(crate) told: Mutex<Vec<String>>,
    /// The cost the engine reports for a heal run.
    pub(crate) cost: Mutex<f64>,
    /// A retry or revise the engine refuses, with its reason.
    pub(crate) refuse_retry: Mutex<Option<String>>,
    /// A rerun on a fresh definition the engine refuses.
    pub(crate) refuse_rerun: Mutex<Option<RetryRefusal>>,
}

impl HealRerunEngine for Recorder {
    fn retry_fresh_at(
        &self,
        _project: &str,
        run: &str,
        failure_key: &str,
        commit: &str,
    ) -> Result<(), RetryRefusal> {
        self.told
            .lock()
            .unwrap()
            .push(format!("retry_fresh_at {run} {failure_key} {commit}"));
        match self.refuse_rerun.lock().unwrap().clone() {
            Some(refusal) => Err(refusal),
            None => Ok(()),
        }
    }
}

/// The roll coordinator's answer: master, unless a test sets another.
#[derive(Default)]
pub(crate) struct TestRoll {
    pub(crate) master: Arc<Mutex<Option<String>>>,
    pub(crate) answer: Mutex<Option<RerunCommit>>,
    pub(crate) includes: Mutex<Option<bool>>,
    /// Commits that do not include the landed fix (a run's old pin), whatever `includes` says.
    pub(crate) lacking: Mutex<Vec<String>>,
    /// The lanes asked about, in order.
    pub(crate) asked: Mutex<Vec<Option<String>>>,
}

impl HealRoll for TestRoll {
    fn commit_for_rerun(&self, _project: &str, lane: Option<&str>) -> RerunCommit {
        self.asked.lock().unwrap().push(lane.map(str::to_string));
        if let Some(answer) = self.answer.lock().unwrap().clone() {
            return answer;
        }
        match self.master.lock().unwrap().clone() {
            Some(master) => RerunCommit::Use(master),
            None => RerunCommit::Wait("the project's master commit cannot be read".into()),
        }
    }

    fn includes(&self, _project: &str, commit: &str, _landed: &str) -> bool {
        if self.lacking.lock().unwrap().iter().any(|old| old == commit) {
            return false;
        }
        // Master was read after the fix landed on it.
        self.includes.lock().unwrap().unwrap_or(true)
    }
}

impl HealEngine for Recorder {
    fn start(&self, _project: &str, _request: StartRequest) -> Result<String, String> {
        Err("the recorder starts nothing".into())
    }

    fn cancel(&self, _project: &str, run: &str, reason: &str) -> Result<(), String> {
        self.told
            .lock()
            .unwrap()
            .push(format!("cancel {run}: {reason}"));
        Ok(())
    }

    fn retry(&self, _project: &str, run: &str, key: &str, fresh: bool) -> Result<(), String> {
        self.told
            .lock()
            .unwrap()
            .push(format!("retry {run} {key} {fresh}"));
        match self.refuse_retry.lock().unwrap().clone() {
            Some(reason) => Err(reason),
            None => Ok(()),
        }
    }

    fn revise(&self, _project: &str, run: &str, key: &str, comment: &str) -> Result<(), String> {
        self.told
            .lock()
            .unwrap()
            .push(format!("revise {run} {key}: {comment}"));
        Ok(())
    }

    fn cost_usd(&self, _project: &str, _run: &str) -> f64 {
        *self.cost.lock().unwrap()
    }
}

impl HealWorkingCopies for Recorder {
    fn create(&self, _project: &str, name: &str, _author: &Author) -> Result<PathBuf, String> {
        Ok(PathBuf::from(format!("/copies/{name}")))
    }

    fn abandon(&self, _project: &str, name: &str) -> Result<(), String> {
        self.told.lock().unwrap().push(format!("abandon {name}"));
        Ok(())
    }

    fn put_run_file(&self, _: &str, _: &str, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
}

impl EnvironmentSink for Recorder {
    fn alert(&self, _project: &str, row: &AlertRow) {
        self.environment.lock().unwrap().push(row.line.key.clone());
    }
}

impl InboxSink for Recorder {
    fn deliver(&self, _project: &str, item: &InboxAlert) -> Result<(), HealError> {
        self.inbox.lock().unwrap().push(item.clone());
        Ok(())
    }
}

impl StallStops for Recorder {
    fn stop_stalled(
        &self,
        _project: &str,
        run_id: &str,
        node_key: &str,
    ) -> Result<(), crate::core::heal_error::HealError> {
        self.stalls
            .lock()
            .unwrap()
            .push((run_id.to_string(), node_key.to_string()));
        Ok(())
    }
}

impl JobHeals for Recorder {
    fn set_heals(
        &self,
        _project: &str,
        job: &str,
        heals: u32,
    ) -> Result<(), crate::core::heal_error::HealError> {
        self.heals.lock().unwrap().push((job.to_string(), heals));
        Ok(())
    }
}

/// The overrun stops the coordinator asked for, each with whether the stop row of its run was
/// already in the store when it was asked; a refusal a test sets.
pub(crate) struct FakeOverrunStops {
    store: Arc<FakeStore>,
    pub(crate) calls: Mutex<Vec<(String, String, StopOptions, bool)>>,
    pub(crate) refuse: Mutex<Option<String>>,
}

impl OverrunStops for FakeOverrunStops {
    fn stop_overrun(
        &self,
        _project: &str,
        run_id: &str,
        node_key: &str,
        stop: StopOptions,
    ) -> Result<(), crate::core::heal_error::HealError> {
        let row_written = self
            .store
            .scan(HEAL_NAMESPACE, OVERRUN_PREFIX)
            .unwrap()
            .iter()
            .any(|(_, value)| {
                OverrunStop::from_json(json_of(value).unwrap()).is_ok_and(|row| row.run == run_id)
            });
        self.calls.lock().unwrap().push((
            run_id.to_string(),
            node_key.to_string(),
            stop,
            row_written,
        ));
        match self.refuse.lock().unwrap().clone() {
            Some(why) => Err(crate::core::heal_error::HealError::Failed(anyhow::anyhow!(
                why
            ))),
            None => Ok(()),
        }
    }
}

/// Whether the line's test still fires, as a test sets it.
#[derive(Default)]
pub(crate) struct Firing(pub(crate) Mutex<bool>);

impl OverrunFiring for Firing {
    fn fires(&self, _project: &str, _run_id: &str, _key: &str) -> bool {
        *self.0.lock().unwrap()
    }
}

/// `watch.interval_seconds` of the fixture, in milliseconds.
pub(crate) const INTERVAL_MS: i64 = 60_000;

pub(crate) struct Fixture {
    pub(crate) store: Arc<FakeStore>,
    pub(crate) runs: Arc<Runs>,
    pub(crate) bounds: Arc<Bounds>,
    pub(crate) recorder: Arc<Recorder>,
    pub(crate) would_heal: Arc<WouldHeal>,
    pub(crate) landing: Arc<FakeLanding>,
    pub(crate) roll: Arc<TestRoll>,
    pub(crate) overrun_stops: Arc<FakeOverrunStops>,
    pub(crate) firing: Arc<Firing>,
    /// The heal budget the coordinator reaches; none (self-healing off) unless a test sets one.
    pub(crate) budgets: Arc<FakeBudgets>,
    /// The coordinator's clock.
    pub(crate) now: Arc<Mutex<Timestamp>>,
    pub(crate) coordinator: Coordinator,
}

pub(crate) fn facts(workflow: &str, job: &str) -> RunFacts {
    RunFacts {
        workflow: workflow.into(),
        job: job.into(),
        ..RunFacts::default()
    }
}

pub(crate) fn alert(seq: u64, watcher: &str, key: &str, run: &str, to: To) -> AlertRow {
    AlertRow {
        line: AlertLine {
            schema: ALERT_SCHEMA.into(),
            seq,
            at: NOW,
            watcher: watcher.into(),
            kind: Severity::Alert,
            key: key.into(),
            target: if run.is_empty() {
                Target::Location("drive".into())
            } else {
                Target::Run(run.into())
            },
            severity: Severity::Alert,
            to,
            text: format!("{key} happened"),
            late: false,
            again: false,
            notified: false,
        },
        state: AlertState::Woke,
        routed_to: match to {
            To::Healer => RoutedTo::Healer,
            To::Environment => RoutedTo::Environment,
            To::Person => RoutedTo::Person,
        },
        at: NOW,
    }
}

impl Fixture {
    pub(crate) fn new() -> Self {
        Self::with_start(None)
    }

    pub(crate) fn with_start(start: Option<Arc<dyn crate::heal::heal_seams::HealStart>>) -> Self {
        let store = Arc::new(FakeStore::default());
        let runs = Arc::new(Runs::default());
        let bounds = Arc::new(Bounds {
            enabled: Mutex::new(true),
            max_per_job: Mutex::new(3),
            same_key_limit: Mutex::new(2),
            rerun: Mutex::new(true),
            timeout_minutes: Mutex::new(60),
            notes_max_lines: Mutex::new(None),
            overrun_cancel: Mutex::new(false),
        });
        let recorder = Arc::new(Recorder::default());
        let would_heal = Arc::new(WouldHeal::default());
        let landing = Arc::new(FakeLanding::default());
        let roll = Arc::new(TestRoll::default());
        let now = Arc::new(Mutex::new(NOW));
        let clock = now.clone();
        let overrun_stops = Arc::new(FakeOverrunStops {
            store: store.clone(),
            calls: Mutex::new(Vec::new()),
            refuse: Mutex::new(None),
        });
        let firing = Arc::new(Firing::default());
        let budgets = Arc::new(FakeBudgets::default());
        let coordinator = Coordinator::new(
            PROJECT,
            store.clone(),
            CoordinatorSeams {
                runs: runs.clone(),
                bounds: bounds.clone(),
                environment: recorder.clone(),
                inbox: recorder.clone(),
                start: start.unwrap_or_else(|| would_heal.clone()),
                stalls: recorder.clone(),
                jobs: recorder.clone(),
                definitions: Arc::new(NoDefinitionEdit),
                engine: recorder.clone(),
                copies: recorder.clone(),
                landing: landing.clone(),
                roll: roll.clone(),
                rerun: recorder.clone(),
                budgets: budgets.clone(),
                enabled: Arc::new(|| true),
            },
            Arc::new(move || *clock.lock().unwrap()),
        )
        .with_overrun(OverrunSeams {
            stops: overrun_stops.clone(),
            firing: firing.clone(),
            interval_ms: Arc::new(|| INTERVAL_MS),
        });
        Self {
            store,
            runs,
            bounds,
            recorder,
            would_heal,
            landing,
            roll,
            overrun_stops,
            firing,
            budgets,
            now,
            coordinator,
        }
    }

    /// Another coordinator of the project over the fixture's store and seams: another process's.
    pub(crate) fn another_coordinator(&self) -> Coordinator {
        let clock = self.now.clone();
        Coordinator::new(
            PROJECT,
            self.store.clone(),
            CoordinatorSeams {
                runs: self.runs.clone(),
                bounds: self.bounds.clone(),
                environment: self.recorder.clone(),
                inbox: self.recorder.clone(),
                start: self.would_heal.clone(),
                stalls: self.recorder.clone(),
                jobs: self.recorder.clone(),
                definitions: Arc::new(NoDefinitionEdit),
                engine: self.recorder.clone(),
                copies: self.recorder.clone(),
                landing: self.landing.clone(),
                roll: self.roll.clone(),
                rerun: self.recorder.clone(),
                budgets: self.budgets.clone(),
                enabled: Arc::new(|| true),
            },
            Arc::new(move || *clock.lock().unwrap()),
        )
        .with_overrun(OverrunSeams {
            stops: self.overrun_stops.clone(),
            firing: self.firing.clone(),
            interval_ms: Arc::new(|| INTERVAL_MS),
        })
    }

    pub(crate) fn add_run(&self, id: &str, facts: RunFacts) {
        self.run(id, facts);
    }

    pub(crate) fn run(&self, id: &str, facts: RunFacts) {
        self.runs.0.lock().unwrap().insert(id.to_string(), facts);
    }

    /// Offers `row` to the coordinator the way the router does: its row is stored first.
    pub(crate) fn offer(&self, row: &AlertRow) -> Outcome {
        self.store.put_alert(row);
        self.coordinator.on_alert(row).unwrap()
    }

    pub(crate) fn started(&self, outcome: Outcome) -> String {
        match outcome {
            Outcome::Started { heal_id } => heal_id,
            other => panic!("expected a heal, got {other:?}"),
        }
    }
}

#[test]
fn a_missing_drive_alert_reaches_the_environment_handler_and_no_heal_is_counted() {
    let fixture = Fixture::new();
    fixture.run("r1", facts("build", "job1"));
    let drive = alert(1, "missing-drive", "drive:backup", "", To::Environment);

    assert_eq!(fixture.offer(&drive), Outcome::Environment);

    assert_eq!(
        *fixture.recorder.environment.lock().unwrap(),
        vec!["drive:backup".to_string()]
    );
    assert_eq!(fixture.store.count("job1"), None);
    assert!(fixture.recorder.heals.lock().unwrap().is_empty());
    assert!(fixture.would_heal.entries().is_empty());
    assert_eq!(*fixture.store.commits.lock().unwrap(), 0);
}

#[test]
fn a_failure_of_the_environment_class_is_never_a_heal() {
    let fixture = Fixture::new();
    fixture.run("r1", facts("build", "job1"));
    let halt = alert(1, "halt", "environment:disk below floor:", "r1", To::Healer);

    assert_eq!(fixture.offer(&halt), Outcome::Environment);
    assert_eq!(fixture.store.count("job1"), None);
}

#[test]
fn a_second_alert_with_the_same_key_while_a_heal_runs_is_muted_and_another_key_is_queued() {
    let fixture = Fixture::new();
    fixture.run("r1", facts("build", "job1"));
    let first = alert(
        1,
        "halt",
        "definition:node output invalid:write",
        "r1",
        To::Healer,
    );
    let heal_id = fixture.started(fixture.offer(&first));
    assert_eq!(fixture.would_heal.entries().len(), 1);

    let again = alert(
        2,
        "halt",
        "definition:node output invalid:write",
        "r1",
        To::Healer,
    );
    assert_eq!(
        fixture.offer(&again),
        Outcome::Muted {
            heal_id: heal_id.clone()
        }
    );
    assert_eq!(
        fixture.store.alert(2).state,
        AlertState::Muted {
            heal_id: Some(heal_id.clone())
        }
    );
    let active = fixture.coordinator.active_heal("build").unwrap().unwrap();
    assert_eq!(active.muted, 1);
    assert_eq!(active.muted_text(), "muted, heal 1 of 3 in progress");

    let other = alert(
        3,
        "halt",
        "task:program exited nonzero:test",
        "r1",
        To::Healer,
    );
    assert_eq!(fixture.offer(&other), Outcome::Queued);

    // Nothing else started, and only the first heal was counted.
    assert_eq!(fixture.would_heal.entries().len(), 1);
    assert_eq!(fixture.store.count("job1"), Some(1));
    let queued: QueueItem = QueueItem::from_json(
        &fixture
            .store
            .json(HEAL_NAMESPACE, &queue_key("build", 1))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(queued.key, "task:program exited nonzero:test");

    // The heal ends: the muted alert shows again and the queued item is released.
    let released = fixture.coordinator.heal_ended(&heal_id).unwrap().unwrap();
    assert!(matches!(released, Outcome::Started { .. }));
    assert_eq!(fixture.store.alert(2).state, AlertState::Shown);
    assert_eq!(fixture.would_heal.entries().len(), 2);
    assert_eq!(fixture.store.count("job1"), Some(2));
    assert!(
        fixture
            .store
            .get(HEAL_NAMESPACE, &queue_key("build", 1))
            .is_none()
    );
}

#[test]
fn heals_of_different_workflows_run_at_once() {
    let fixture = Fixture::new();
    fixture.run("r1", facts("build", "job1"));
    fixture.run("r2", facts("deploy", "job2"));
    fixture.started(fixture.offer(&alert(1, "halt", "task:a", "r1", To::Healer)));
    fixture.started(fixture.offer(&alert(2, "halt", "task:b", "r2", To::Healer)));
    assert_eq!(fixture.would_heal.entries().len(), 2);
}

#[test]
fn the_fourth_heal_of_a_job_is_refused_and_goes_to_the_person() {
    let fixture = Fixture::new();
    fixture.run("r1", facts("build", "job1"));
    for (seq, key) in [(1, "task:a"), (2, "task:b"), (3, "task:c")] {
        let heal_id = fixture.started(fixture.offer(&alert(seq, "halt", key, "r1", To::Healer)));
        fixture.coordinator.heal_ended(&heal_id).unwrap();
    }
    assert_eq!(fixture.store.count("job1"), Some(3));

    let outcome = fixture.offer(&alert(4, "halt", "task:d", "r1", To::Healer));
    assert!(matches!(outcome, Outcome::Refused { .. }), "{outcome:?}");

    assert_eq!(fixture.store.count("job1"), Some(3));
    assert_eq!(fixture.would_heal.entries().len(), 3);
    assert_eq!(
        *fixture.recorder.heals.lock().unwrap(),
        vec![
            ("job1".to_string(), 1),
            ("job1".to_string(), 2),
            ("job1".to_string(), 3)
        ]
    );
    let log =
        HealLogRow::from_json(&fixture.store.json(HEAL_NAMESPACE, &log_key(1)).unwrap()).unwrap();
    assert!(log.action.starts_with("person: "), "{}", log.action);
    assert_eq!(log.key, "task:d");
    let notices = fixture.recorder.inbox.lock().unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].target, "run:r1");
}

#[test]
fn with_a_same_key_limit_of_three_the_second_repeat_after_fixes_is_refused_and_the_first_is_not() {
    let fixture = Fixture::new();
    *fixture.bounds.same_key_limit.lock().unwrap() = 3;
    *fixture.bounds.max_per_job.lock().unwrap() = 10;
    fixture.run("r1", facts("build", "job1"));

    let first = fixture.started(fixture.offer(&alert(1, "halt", "task:a", "r1", To::Healer)));
    fixture.coordinator.fix_landed(&first).unwrap();
    fixture.coordinator.heal_ended(&first).unwrap();

    let repeat = fixture.started(fixture.offer(&alert(2, "halt", "task:a", "r1", To::Healer)));
    fixture.coordinator.fix_landed(&repeat).unwrap();
    fixture.coordinator.heal_ended(&repeat).unwrap();
    let streak = Streak::from_json(
        &fixture
            .store
            .json(HEAL_NAMESPACE, &streak_key("job1"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(streak.count, 2);

    let third = fixture.offer(&alert(3, "halt", "task:a", "r1", To::Healer));
    assert!(matches!(third, Outcome::Refused { .. }), "{third:?}");
    assert_eq!(fixture.store.count("job1"), Some(2));
}

#[test]
fn with_the_default_limit_the_first_failure_with_the_key_after_its_fix_is_refused() {
    let fixture = Fixture::new();
    fixture.run("r1", facts("build", "job1"));
    let first = fixture.started(fixture.offer(&alert(1, "halt", "task:a", "r1", To::Healer)));
    fixture.coordinator.fix_landed(&first).unwrap();
    fixture.coordinator.heal_ended(&first).unwrap();
    let outcome = fixture.offer(&alert(2, "halt", "task:a", "r1", To::Healer));
    assert!(matches!(outcome, Outcome::Refused { .. }), "{outcome:?}");
}

#[test]
fn another_key_resets_the_streak() {
    let fixture = Fixture::new();
    fixture.run("r1", facts("build", "job1"));
    let first = fixture.started(fixture.offer(&alert(1, "halt", "task:a", "r1", To::Healer)));
    fixture.coordinator.fix_landed(&first).unwrap();
    fixture.coordinator.heal_ended(&first).unwrap();
    let other = fixture.started(fixture.offer(&alert(2, "halt", "task:b", "r1", To::Healer)));
    fixture.coordinator.heal_ended(&other).unwrap();
    // `task:a` is a fresh occurrence again.
    fixture.started(fixture.offer(&alert(3, "halt", "task:a", "r1", To::Healer)));
}

#[test]
fn an_alert_on_a_run_parked_on_a_prerequisite_is_shown_and_never_queued_or_counted() {
    let fixture = Fixture::new();
    let mut parked = facts("build", "job1");
    parked.prerequisite_only = true;
    fixture.run("r1", parked);
    fixture.run("r2", facts("build", "job1"));
    // A heal for the workflow is in progress, so a counted alert would queue.
    let heal_id = fixture.started(fixture.offer(&alert(1, "halt", "task:a", "r2", To::Healer)));
    fixture.coordinator.fix_landed(&heal_id).unwrap();
    let streak_before = fixture.store.json(HEAL_NAMESPACE, &streak_key("job1"));
    let commits = *fixture.store.commits.lock().unwrap();

    let outcome = fixture.offer(&alert(2, "halt", "task:a", "r1", To::Healer));

    assert_eq!(outcome, Outcome::Shown);
    assert_eq!(fixture.store.alert(2).state, AlertState::Shown);
    assert!(
        fixture
            .store
            .get(HEAL_NAMESPACE, &queue_key("build", 1))
            .is_none()
    );
    assert_eq!(fixture.store.count("job1"), Some(1));
    assert_eq!(
        fixture.store.json(HEAL_NAMESPACE, &streak_key("job1")),
        streak_before
    );
    // The only write was the alert row's state.
    assert_eq!(*fixture.store.commits.lock().unwrap(), commits + 1);
    assert_eq!(fixture.would_heal.entries().len(), 1);
}

#[test]
fn a_store_failure_reaches_the_caller_with_its_exact_text() {
    let fixture = Fixture::new();
    *fixture.store.fail_commits.lock().unwrap() = Some("the state store is gone".to_string());

    assert_eq!(
        fixture.coordinator.pause().unwrap_err().to_string(),
        "the state store is gone"
    );
    assert_eq!(
        fixture
            .coordinator
            .job_ended("job1")
            .unwrap_err()
            .to_string(),
        "the state store is gone"
    );
    assert!(fixture.store.get(HEAL_NAMESPACE, PAUSED_KEY).is_none());
}

#[test]
fn pause_stops_new_heals_and_stops_no_run_or_running_heal() {
    let fixture = Fixture::new();
    fixture.run("r1", facts("build", "job1"));
    fixture.run("r2", facts("deploy", "job2"));
    let heal_id = fixture.started(fixture.offer(&alert(1, "halt", "task:a", "r1", To::Healer)));

    fixture.coordinator.pause().unwrap();
    assert!(fixture.store.get(HEAL_NAMESPACE, PAUSED_KEY).is_some());
    assert!(!fixture.coordinator.healing_on("r2"));
    assert_eq!(
        fixture.offer(&alert(2, "halt", "task:b", "r2", To::Healer)),
        Outcome::Ignored
    );
    assert_eq!(fixture.would_heal.entries().len(), 1);
    assert_eq!(fixture.store.count("job2"), None);
    // The running heal is still there and no try was stopped.
    assert_eq!(
        fixture
            .coordinator
            .active_heal("build")
            .unwrap()
            .unwrap()
            .heal_id,
        heal_id
    );
    assert!(fixture.recorder.stalls.lock().unwrap().is_empty());

    fixture.coordinator.resume().unwrap();
    assert!(fixture.coordinator.healing_on("r2"));
    fixture.started(fixture.offer(&alert(3, "halt", "task:b", "r2", To::Healer)));
}

#[test]
fn a_heal_that_ends_while_paused_starts_nothing_and_resume_releases_the_queue() {
    let fixture = Fixture::new();
    fixture.run("r1", facts("build", "job1"));
    let heal_id = fixture.started(fixture.offer(&alert(1, "halt", "task:a", "r1", To::Healer)));
    assert_eq!(
        fixture.offer(&alert(2, "halt", "task:b", "r1", To::Healer)),
        Outcome::Queued
    );

    fixture.coordinator.pause().unwrap();
    fixture.coordinator.heal_ended(&heal_id).unwrap();

    assert_eq!(fixture.would_heal.entries().len(), 1);
    assert!(fixture.coordinator.active_heal("build").unwrap().is_none());
    assert!(
        fixture
            .store
            .get(HEAL_NAMESPACE, &queue_key("build", 1))
            .is_some()
    );

    fixture.coordinator.resume().unwrap();

    assert_eq!(fixture.would_heal.entries().len(), 2);
    assert!(
        fixture
            .store
            .get(HEAL_NAMESPACE, &queue_key("build", 1))
            .is_none()
    );
    assert!(fixture.coordinator.active_heal("build").unwrap().is_some());
}

#[test]
fn a_heal_is_in_flight_for_its_run_until_it_ends() {
    let fixture = Fixture::new();
    let runs = ["r1".to_string()];
    // First use: no rows, no heal.
    assert!(!fixture.coordinator.heal_in_flight(&runs));
    fixture.run("r1", facts("build", "job1"));
    let heal_id = fixture.started(fixture.offer(&alert(1, "halt", "task:a", "r1", To::Healer)));
    assert!(fixture.coordinator.heal_in_flight(&runs));
    assert!(!fixture.coordinator.heal_in_flight(&["r2".to_string()]));
    assert!(!fixture.coordinator.heal_in_flight(&[]));
    fixture.coordinator.heal_ended(&heal_id).unwrap();
    assert!(!fixture.coordinator.heal_in_flight(&runs));
}

#[test]
fn a_heal_queued_behind_another_counts_as_in_flight_for_its_run() {
    let fixture = Fixture::new();
    fixture.run("r1", facts("build", "job1"));
    fixture.run("r2", facts("build", "job2"));
    let first = fixture.started(fixture.offer(&alert(1, "halt", "task:a", "r1", To::Healer)));
    let second = alert(2, "halt", "task:b", "r2", To::Healer);
    assert_eq!(fixture.offer(&second), Outcome::Queued);
    let queued = ["r2".to_string()];
    assert!(
        fixture
            .coordinator
            .active_heal("build")
            .unwrap()
            .unwrap()
            .run
            == "r1"
    );
    assert!(
        fixture.coordinator.heal_in_flight(&queued),
        "queued, not active"
    );
    assert!(!fixture.coordinator.heal_in_flight(&["r3".to_string()]));
    fixture.coordinator.heal_ended(&first).unwrap();
    assert!(
        fixture.coordinator.heal_in_flight(&queued),
        "the queued heal started"
    );
}

#[test]
fn a_stall_key_without_a_node_is_ignored_and_stops_nothing() {
    let fixture = Fixture::new();
    fixture.run("r1", facts("build", "job1"));

    let outcome = fixture.offer(&alert(1, "stall", "stall:build", "r1", To::Healer));

    assert_eq!(outcome, Outcome::Ignored);
    assert!(fixture.recorder.stalls.lock().unwrap().is_empty());
}

#[test]
fn a_healer_started_run_with_healing_off_tells_nobody() {
    let fixture = Fixture::new();
    *fixture.bounds.enabled.lock().unwrap() = false;
    let mut by_healer = facts("build", "job1");
    by_healer.healer_started = true;
    fixture.run("r1", by_healer);

    let outcome = fixture.offer(&alert(1, "halt", "task:a", "r1", To::Healer));

    assert_eq!(outcome, Outcome::Ignored);
    assert!(fixture.recorder.inbox.lock().unwrap().is_empty());
}

#[test]
fn a_stall_with_healing_on_stops_the_try_and_is_never_a_heal() {
    let fixture = Fixture::new();
    fixture.run("r1", facts("build", "job1"));
    let stall = alert(1, "stall", "stall:build:write#1", "r1", To::Healer);

    assert_eq!(fixture.offer(&stall), Outcome::Stalled);

    assert_eq!(
        *fixture.recorder.stalls.lock().unwrap(),
        vec![("r1".to_string(), "write#1".to_string())]
    );
    assert_eq!(fixture.store.count("job1"), None);
    assert!(fixture.coordinator.active_heal("build").unwrap().is_none());
    assert!(fixture.would_heal.entries().is_empty());
}

#[test]
fn a_stall_with_healing_off_is_only_shown_and_stops_nothing() {
    let fixture = Fixture::new();
    *fixture.bounds.enabled.lock().unwrap() = false;
    fixture.run("r1", facts("build", "job1"));

    let outcome = fixture.offer(&alert(1, "stall", "stall:build:write#1", "r1", To::Healer));

    assert_eq!(outcome, Outcome::Ignored);
    assert!(fixture.recorder.stalls.lock().unwrap().is_empty());
}

#[test]
fn runs_the_healer_started_and_test_mode_runs_are_never_healed() {
    let fixture = Fixture::new();
    let mut by_healer = facts("build", "job1");
    by_healer.healer_started = true;
    fixture.run("r1", by_healer);
    let mut test_mode = facts("build", "job2");
    test_mode.test_mode = true;
    test_mode.failure_key = Some("task:a".into());
    fixture.run("r2", test_mode);

    assert_eq!(
        fixture.offer(&alert(1, "halt", "task:a", "r1", To::Healer)),
        Outcome::Person
    );
    assert_eq!(
        fixture.offer(&alert(2, "halt", "task:a", "r2", To::Healer)),
        Outcome::Person
    );
    // `heal: now` does not heal them either.
    assert_eq!(fixture.coordinator.heal_now("r2").unwrap(), Outcome::Person);

    assert!(!fixture.coordinator.healing_on("r1"));
    assert!(!fixture.coordinator.healing_on("r2"));
    assert!(fixture.would_heal.entries().is_empty());
    assert_eq!(fixture.store.count("job1"), None);
    assert_eq!(fixture.store.count("job2"), None);
    assert_eq!(fixture.recorder.inbox.lock().unwrap().len(), 3);
}

#[test]
fn healing_is_on_by_the_run_override_then_the_workflow_and_pause_beats_both() {
    let fixture = Fixture::new();
    fixture.run("r1", facts("build", "job1"));

    // The workflow's setting.
    assert!(fixture.coordinator.healing_on("r1"));
    *fixture.bounds.enabled.lock().unwrap() = false;
    assert!(!fixture.coordinator.healing_on("r1"));

    // The run's override beats the workflow's setting, both ways.
    assert!(fixture.coordinator.toggle_run("r1").unwrap());
    assert!(fixture.coordinator.healing_on("r1"));
    *fixture.bounds.enabled.lock().unwrap() = true;
    assert!(!fixture.coordinator.toggle_run("r1").unwrap());
    assert!(!fixture.coordinator.healing_on("r1"));
    assert!(fixture.coordinator.toggle_run("r1").unwrap());
    assert!(fixture.coordinator.healing_on("r1"));

    // Pause beats both.
    fixture.coordinator.pause().unwrap();
    assert!(!fixture.coordinator.healing_on("r1"));
    fixture.coordinator.resume().unwrap();
    assert!(fixture.coordinator.healing_on("r1"));
}

#[test]
fn a_heal_now_is_counted_only_when_its_fix_lands() {
    let fixture = Fixture::new();
    *fixture.bounds.enabled.lock().unwrap() = false;
    let mut failed = facts("build", "job1");
    failed.failure_key = Some("task:a".into());
    fixture.run("r1", failed);

    let heal_id = fixture.started(fixture.coordinator.heal_now("r1").unwrap());
    assert_eq!(fixture.store.count("job1"), None);
    assert!(fixture.recorder.heals.lock().unwrap().is_empty());

    fixture.coordinator.fix_landed(&heal_id).unwrap();
    assert_eq!(fixture.store.count("job1"), Some(1));
    assert_eq!(
        *fixture.recorder.heals.lock().unwrap(),
        vec![("job1".to_string(), 1)]
    );
}

#[test]
fn healing_for_an_ended_job_is_refused() {
    let fixture = Fixture::new();
    fixture.run("r1", facts("build", "job1"));
    fixture.coordinator.job_ended("job1").unwrap();
    let outcome = fixture.offer(&alert(1, "halt", "task:a", "r1", To::Healer));
    assert!(matches!(outcome, Outcome::Refused { .. }), "{outcome:?}");
    assert_eq!(fixture.store.count("job1"), None);
}

#[test]
fn nothing_happens_while_supervision_is_off() {
    let fixture = Fixture::new();
    let off = Coordinator::new(
        PROJECT,
        fixture.store.clone(),
        CoordinatorSeams {
            enabled: Arc::new(|| false),
            runs: fixture.runs.clone(),
            bounds: fixture.bounds.clone(),
            environment: fixture.recorder.clone(),
            inbox: fixture.recorder.clone(),
            start: fixture.would_heal.clone(),
            stalls: fixture.recorder.clone(),
            jobs: fixture.recorder.clone(),
            definitions: Arc::new(NoDefinitionEdit),
            engine: fixture.recorder.clone(),
            copies: fixture.recorder.clone(),
            landing: fixture.landing.clone(),
            roll: fixture.roll.clone(),
            rerun: fixture.recorder.clone(),
            budgets: fixture.budgets.clone(),
        },
        Arc::new(|| NOW),
    );
    fixture.run("r1", facts("build", "job1"));
    let row = alert(1, "halt", "task:a", "r1", To::Healer);
    assert_eq!(off.on_alert(&row).unwrap(), Outcome::Ignored);
    assert!(!off.healing_on("r1"));
    assert!(fixture.would_heal.entries().is_empty());
}

struct Refuses;

impl crate::heal::heal_seams::HealStart for Refuses {
    fn start(
        &self,
        _project: &str,
        _heal: &bongos_supervision_model::heal::ActiveHeal,
    ) -> Result<(), crate::core::heal_error::HealError> {
        Err(crate::core::heal_error::HealError::StartRefused(
            "heal tier x is not in the routing table".into(),
        ))
    }
}

#[test]
fn heal_coordinator_does_not_count_a_heal_whose_start_is_refused() {
    let fixture = Fixture::with_start(Some(Arc::new(Refuses)));
    fixture.run("r1", facts("build", "job1"));
    let row = alert(
        1,
        "halt",
        "definition:node output invalid:write",
        "r1",
        To::Healer,
    );
    assert_eq!(
        fixture.offer(&row),
        Outcome::Refused {
            reason: "heal tier x is not in the routing table".into()
        }
    );
    assert_eq!(fixture.coordinator.active_heal("build").unwrap(), None);
    assert_eq!(fixture.store.count("job1"), Some(0));
    assert_eq!(
        fixture.recorder.heals.lock().unwrap().last(),
        Some(&("job1".to_string(), 0))
    );
}

#[test]
fn toggling_a_definition_with_no_edit_keeps_its_error_text() {
    let fixture = Fixture::new();
    assert_eq!(
        fixture
            .coordinator
            .toggle_definition("build")
            .map_err(|error| error.to_string()),
        Err("editing a workflow definition's [heal] enabled is not available yet".to_string())
    );
}

#[test]
fn heal_seam_errors_keep_their_text() {
    use crate::heal::heal_seams::{NoOverrunStops, OverrunStops as _};
    let refused = NoOverrunStops
        .stop_overrun("p", "r1", "work#1", StopOptions::default())
        .unwrap_err();
    assert_eq!(refused.to_string(), "no engine stops tries in this process");
    let chained =
        crate::core::heal_error::HealError::from(anyhow::anyhow!("disk full").context("ledger"));
    assert_eq!(String::from(chained), "ledger: disk full");
}

/// One item of the fake fix queue.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct FakeItem {
    pub(crate) item: String,
    pub(crate) stops: u32,
    pub(crate) heals: u32,
    /// The engine whose heal claims it.
    pub(crate) claim: Option<String>,
    /// The run id of the heal claim.
    pub(crate) run: String,
    pub(crate) done: bool,
}

/// A fix queue the fake budgets of several engines share: items by stop signature, each begin
/// one change under the lock (the swap of the real queues).
#[derive(Default)]
pub(crate) struct FakeQueue {
    pub(crate) items: Mutex<BTreeMap<String, FakeItem>>,
    /// A begin that fails, with its error.
    pub(crate) fail: Mutex<Option<String>>,
    /// While set, an end or a listing of the claims fails (the queue cannot be reached).
    pub(crate) unreachable: Mutex<bool>,
    /// The claims made so far, for the run id of the next one.
    pub(crate) claims: Mutex<u32>,
}

impl FakeQueue {
    pub(crate) fn only(&self) -> FakeItem {
        let items = self.items.lock().unwrap();
        assert_eq!(items.len(), 1, "{items:?}");
        items.values().next().unwrap().clone()
    }

    fn end(&self, claim: &HealClaim, done: bool) -> Result<(), String> {
        if *self.unreachable.lock().unwrap() {
            return Err("the fix queue cannot be reached".into());
        }
        let mut items = self.items.lock().unwrap();
        if let Some(found) = items.values_mut().find(|found| {
            found.item == claim.item
                && found.claim.as_deref() == Some(claim.engine.as_str())
                && found.run == claim.run
        }) {
            found.claim = None;
            found.done = done;
        }
        Ok(())
    }
}

pub(crate) struct FakeBudget {
    queue: Arc<FakeQueue>,
    engine: String,
    max_heals: u32,
}

impl HealBudget for FakeBudget {
    fn begin_heal(&mut self, stop: &StopFacts) -> Result<HealBegin, String> {
        if let Some(error) = self.queue.fail.lock().unwrap().clone() {
            return Err(error);
        }
        let mut items = self.queue.items.lock().unwrap();
        let next = items.len() + 1;
        let found = items.entry(stop.signature()).or_insert_with(|| FakeItem {
            item: format!("fixes#{next}"),
            ..FakeItem::default()
        });
        found.stops += 1;
        let item = found.item.clone();
        if found.heals >= self.max_heals {
            return Ok(HealBegin::Spent {
                item,
                heals: found.heals,
            });
        }
        if found.claim.is_some() || found.done {
            return Ok(HealBegin::Held {
                item,
                heals: found.heals,
            });
        }
        found.heals += 1;
        found.claim = Some(self.engine.clone());
        let mut claims = self.queue.claims.lock().unwrap();
        *claims += 1;
        found.run = format!("heal-claim-{claims}");
        Ok(HealBegin::Allowed {
            item,
            heals: found.heals,
            engine: self.engine.clone(),
            run: found.run.clone(),
        })
    }

    fn end_heal(&mut self, claim: &HealClaim, healed: bool) -> Result<(), String> {
        self.queue.end(claim, healed)
    }

    fn heal_claims(&mut self) -> Result<Vec<HealClaim>, String> {
        if *self.queue.unreachable.lock().unwrap() {
            return Err("the fix queue cannot be reached".into());
        }
        Ok(self
            .queue
            .items
            .lock()
            .unwrap()
            .values()
            .filter(|found| found.claim.as_deref() == Some(self.engine.as_str()))
            .map(|found| HealClaim {
                item: found.item.clone(),
                engine: self.engine.clone(),
                run: found.run.clone(),
            })
            .collect())
    }
}

/// The budget the coordinator reaches: none until a test sets one, and begins go through it only
/// while self-healing is on.
#[derive(Default)]
pub(crate) struct FakeBudgets {
    budget: Mutex<Option<SharedHealBudget>>,
    off: Mutex<bool>,
}

impl HealBudgets for FakeBudgets {
    fn budget(&self, _project: &str) -> Option<SharedHealBudget> {
        if *self.off.lock().unwrap() {
            return None;
        }
        self.budget.lock().unwrap().clone()
    }

    fn claims(&self, _project: &str) -> Option<SharedHealBudget> {
        self.budget.lock().unwrap().clone()
    }
}

impl Fixture {
    /// Self-healing on: heals are bounded by a budget of `max_heals` over `queue`, for `engine`.
    pub(crate) fn heal_budget(&self, queue: &Arc<FakeQueue>, engine: &str, max_heals: u32) {
        let budget: Box<dyn HealBudget + Send> = Box::new(FakeBudget {
            queue: queue.clone(),
            engine: engine.to_string(),
            max_heals,
        });
        *self.budgets.budget.lock().unwrap() = Some(Arc::new(Mutex::new(budget)));
    }

    /// No budget can be reached (the hosted settings or the queue book not read yet).
    pub(crate) fn no_budget_yet(&self) {
        *self.budgets.budget.lock().unwrap() = None;
    }

    /// Self-healing turned off: no heal begins through the budget, whose claims still end.
    pub(crate) fn self_healing_off(&self) {
        *self.budgets.off.lock().unwrap() = true;
    }

    /// The `budget/` rows, by key.
    pub(crate) fn budget_rows(&self) -> Vec<String> {
        self.store
            .scan(HEAL_NAMESPACE, BUDGET_PREFIX)
            .unwrap()
            .into_iter()
            .map(|(key, _)| key)
            .collect()
    }
}

const SAME_KEY: &str = "definition:node output invalid:write";

/// A heal of the same failure of run `r1`, offered as alert `seq`.
fn same_failure(fixture: &Fixture, seq: u64) -> Outcome {
    fixture.offer(&alert(seq, "halt", SAME_KEY, "r1", To::Healer))
}

fn budgeted_fixture(queue: &Arc<FakeQueue>, engine: &str) -> Fixture {
    let fixture = Fixture::new();
    fixture.run("r1", facts("build", "job1"));
    fixture.heal_budget(queue, engine, 2);
    fixture
}

// With max_heals = 2, the third heal of one signature is refused although the local bounds would
// admit it: no heal starts, nothing is counted locally, and the reason names the fix item.
#[test]
fn the_third_heal_of_one_signature_is_refused_with_max_heals_two() {
    let queue = Arc::new(FakeQueue::default());
    let fixture = budgeted_fixture(&queue, "desk");
    for seq in 1..=2 {
        let heal_id = fixture.started(same_failure(&fixture, seq));
        fixture.coordinator.heal_ended(&heal_id).unwrap();
    }
    assert_eq!(fixture.store.count("job1"), Some(2));

    let outcome = same_failure(&fixture, 3);

    let Outcome::Refused { reason } = outcome else {
        panic!("expected a refusal, got {outcome:?}");
    };
    assert!(reason.contains("fixes#1"), "{reason}");
    assert!(reason.contains("spent"), "{reason}");
    assert_eq!(fixture.would_heal.entries().len(), 2);
    assert_eq!(fixture.store.count("job1"), Some(2));
    let item = queue.only();
    assert_eq!((item.stops, item.heals, item.claim), (3, 2, None));
    assert!(!item.done, "the fix workflow takes the open item");
}

// A second engine (its own coordinator and store, the same fix queue) continues the count: the
// first engine's heal counted on the item, so after the second engine's heal the first engine's
// next one is spent.
#[test]
fn a_second_engine_continues_the_count() {
    let queue = Arc::new(FakeQueue::default());
    let desk = budgeted_fixture(&queue, "desk");
    let laptop = budgeted_fixture(&queue, "laptop");

    let first = desk.started(same_failure(&desk, 1));
    desk.coordinator.heal_ended(&first).unwrap();
    let second = laptop.started(same_failure(&laptop, 1));
    assert_eq!(queue.only().claim.as_deref(), Some("laptop"));
    laptop.coordinator.heal_ended(&second).unwrap();

    let third = same_failure(&desk, 2);
    assert!(matches!(third, Outcome::Refused { .. }), "{third:?}");
    assert_eq!(queue.only().heals, 2);
    assert_eq!(desk.store.count("job1"), Some(1));
    assert_eq!(laptop.store.count("job1"), Some(1));
}

// The item a heal holds while another engine heals it is not healed here too.
#[test]
fn an_item_another_engine_heals_starts_no_heal_here() {
    let queue = Arc::new(FakeQueue::default());
    let desk = budgeted_fixture(&queue, "desk");
    let laptop = budgeted_fixture(&queue, "laptop");
    desk.started(same_failure(&desk, 1));

    let outcome = same_failure(&laptop, 1);

    assert!(
        matches!(&outcome, Outcome::Refused { reason } if reason.contains("held")),
        "{outcome:?}"
    );
    assert!(laptop.would_heal.entries().is_empty());
    assert_eq!(queue.only().claim.as_deref(), Some("desk"));
}

// A failed heal (its end has no healed row) releases its claim: the item stays open for the fix
// workflow, not done. A heal whose rerun healed settles the item as done.
#[test]
fn a_failed_heal_leaves_the_item_open_and_a_healed_one_settles_it() {
    let queue = Arc::new(FakeQueue::default());
    let fixture = budgeted_fixture(&queue, "desk");
    let heal_id = fixture.started(same_failure(&fixture, 1));
    assert_eq!(queue.only().claim.as_deref(), Some("desk"));

    fixture.coordinator.heal_ended(&heal_id).unwrap();

    let item = queue.only();
    assert_eq!((item.claim, item.done), (None, false));
    assert!(
        fixture
            .store
            .scan(HEAL_NAMESPACE, BUDGET_PREFIX)
            .unwrap()
            .is_empty(),
        "the claim's row went with the heal"
    );

    let heal_id = fixture.started(same_failure(&fixture, 2));
    let healed = HealLogRow {
        at: NOW,
        run: "r1".into(),
        workflow: "build".into(),
        key: SAME_KEY.into(),
        action: "edit".into(),
        outcome: "healed".into(),
        heal_id: Some(heal_id.clone()),
        ..HealLogRow::default()
    };
    fixture
        .store
        .commit(&[HealOp::put_heal(log_key(90), healed.to_json())])
        .unwrap();
    fixture.coordinator.heal_ended(&heal_id).unwrap();

    let item = queue.only();
    assert_eq!((item.claim, item.done, item.heals), (None, true, 2));
}

// A heal the engine refuses to start after it was recorded releases its claim; the item keeps
// the heal counted (a crash after the begin costs one heal and never adds one).
#[test]
fn a_heal_whose_start_is_refused_releases_its_claim() {
    let queue = Arc::new(FakeQueue::default());
    let fixture = budgeted_fixture(&queue, "desk");
    let heal_id = fixture.started(same_failure(&fixture, 1));

    fixture
        .coordinator
        .start_refused(&heal_id, "the engine is gone")
        .unwrap();

    let item = queue.only();
    assert_eq!((item.heals, item.claim, item.done), (1, None, false));
}

// A start that fails at once gives the local count back, and releases the item's claim with the
// heal still counted on the item.
#[test]
fn a_start_that_fails_releases_the_claim_and_keeps_the_items_count() {
    let queue = Arc::new(FakeQueue::default());
    let fixture = Fixture::with_start(Some(Arc::new(Refuses)));
    fixture.run("r1", facts("build", "job1"));
    fixture.heal_budget(&queue, "desk", 2);

    let outcome = same_failure(&fixture, 1);

    assert!(matches!(outcome, Outcome::Refused { .. }), "{outcome:?}");
    assert_eq!(fixture.store.count("job1"), Some(0));
    let item = queue.only();
    assert_eq!((item.heals, item.claim), (1, None));
    assert!(
        fixture
            .store
            .scan(HEAL_NAMESPACE, BUDGET_PREFIX)
            .unwrap()
            .is_empty()
    );
}

// A begin that fails starts no heal, counts nothing and files nothing new: the refusal goes to the
// person as a log row and a notice; nothing is filed in the fix queue.
#[test]
fn a_failed_begin_starts_no_heal_and_files_nothing() {
    let queue = Arc::new(FakeQueue::default());
    *queue.fail.lock().unwrap() = Some("the remote cannot be reached".into());
    let fixture = budgeted_fixture(&queue, "desk");

    let outcome = same_failure(&fixture, 1);

    let Outcome::Refused { reason } = outcome else {
        panic!("expected a refusal, got {outcome:?}");
    };
    assert!(reason.contains("the remote cannot be reached"), "{reason}");
    assert!(fixture.would_heal.entries().is_empty());
    assert_eq!(fixture.store.count("job1"), None);
    assert!(queue.items.lock().unwrap().is_empty());
    assert_eq!(fixture.coordinator.active_heal("build").unwrap(), None);
}

/// Records the heals the fix queue had counted when each heal was started.
struct SeesTheCount(Arc<FakeQueue>, Mutex<Vec<u32>>);

impl crate::heal::heal_seams::HealStart for SeesTheCount {
    fn start(
        &self,
        _project: &str,
        _heal: &bongos_supervision_model::heal::ActiveHeal,
    ) -> Result<(), crate::core::heal_error::HealError> {
        let heals = self.0.only().heals;
        self.1.lock().unwrap().push(heals);
        Ok(())
    }
}

// The item's count is bumped before the heal starts: a crash between the two has cost a heal and
// never adds one.
#[test]
fn the_count_is_bumped_before_the_heal_starts() {
    let queue = Arc::new(FakeQueue::default());
    let start = Arc::new(SeesTheCount(queue.clone(), Mutex::new(Vec::new())));
    let fixture = Fixture::with_start(Some(start.clone()));
    fixture.run("r1", facts("build", "job1"));
    fixture.heal_budget(&queue, "desk", 2);

    let heal_id = fixture.started(same_failure(&fixture, 1));
    fixture.coordinator.heal_ended(&heal_id).unwrap();
    fixture.started(same_failure(&fixture, 2));

    assert_eq!(*start.1.lock().unwrap(), vec![1, 2]);
}

// With self-healing off there is no budget: heals are bounded by the local count only, so the
// third heal of one signature starts (max_per_job is 3).
#[test]
fn off_uses_the_local_count_only() {
    let fixture = Fixture::new();
    fixture.run("r1", facts("build", "job1"));
    for seq in 1..=3 {
        let heal_id = fixture.started(same_failure(&fixture, seq));
        fixture.coordinator.heal_ended(&heal_id).unwrap();
    }
    assert_eq!(fixture.store.count("job1"), Some(3));
    assert!(
        fixture
            .store
            .scan(HEAL_NAMESPACE, BUDGET_PREFIX)
            .unwrap()
            .is_empty()
    );
    let fourth = same_failure(&fixture, 4);
    assert!(matches!(fourth, Outcome::Refused { .. }), "{fourth:?}");
}

// `heal: now` is a person's ask: the budget does not bound it.
#[test]
fn heal_now_is_not_bounded_by_the_budget() {
    let queue = Arc::new(FakeQueue::default());
    let fixture = Fixture::new();
    fixture.run(
        "r1",
        RunFacts {
            failure_key: Some(SAME_KEY.into()),
            ..facts("build", "job1")
        },
    );
    fixture.heal_budget(&queue, "desk", 0);

    let outcome = fixture.coordinator.heal_now("r1").unwrap();

    assert!(matches!(outcome, Outcome::Started { .. }), "{outcome:?}");
    assert!(queue.items.lock().unwrap().is_empty());
}

// The process died between the begin (the item claimed for this engine) and the commit that
// records the heal: no `budget/` row names the claim, and the next start releases it to the fix
// workflow, with the heal still counted on the item.
#[test]
fn a_claim_left_by_a_crash_before_the_commit_is_released_at_the_next_start() {
    let queue = Arc::new(FakeQueue::default());
    let fixture = budgeted_fixture(&queue, "desk");
    let mut crashed = FakeBudget {
        queue: queue.clone(),
        engine: "desk".into(),
        max_heals: 2,
    };
    let stop = crate::router::notices::alert_stop(Some("r1"), SAME_KEY, "halt");
    assert!(matches!(
        crashed.begin_heal(&stop).unwrap(),
        HealBegin::Allowed { .. }
    ));
    assert_eq!(queue.only().claim.as_deref(), Some("desk"));

    let restarted = fixture.another_coordinator();
    restarted.started().unwrap();

    let item = queue.only();
    assert_eq!((item.claim, item.done, item.heals), (None, false, 1));
}

// A heal in progress at a restart keeps its claim: its row names it.
#[test]
fn a_live_heals_claim_is_not_released_at_a_start() {
    let queue = Arc::new(FakeQueue::default());
    let fixture = budgeted_fixture(&queue, "desk");
    let heal_id = fixture.started(same_failure(&fixture, 1));

    let restarted = fixture.another_coordinator();
    restarted.started().unwrap();
    let swept = restarted.sweep_claims().unwrap();

    assert_eq!(swept, Default::default());
    assert_eq!(queue.only().claim.as_deref(), Some("desk"));
    assert_eq!(
        fixture.budget_rows(),
        vec![format!("{BUDGET_PREFIX}{heal_id}")]
    );
    assert!(restarted.active_heal("build").unwrap().is_some());
}

// Another engine's heal claims are not this engine's to release.
#[test]
fn a_start_leaves_another_engines_claims() {
    let queue = Arc::new(FakeQueue::default());
    let desk = budgeted_fixture(&queue, "desk");
    let laptop = budgeted_fixture(&queue, "laptop");
    laptop.started(same_failure(&laptop, 1));

    let swept = desk.coordinator.sweep_claims().unwrap();

    assert!(swept.released.is_empty(), "{swept:?}");
    assert_eq!(queue.only().claim.as_deref(), Some("laptop"));
}

// Self-healing turned off mid-heal: the heal's end still releases the claim, through the queue
// and engine its row names.
#[test]
fn a_heal_ended_after_self_healing_was_turned_off_still_releases_its_claim() {
    let queue = Arc::new(FakeQueue::default());
    let fixture = budgeted_fixture(&queue, "desk");
    let heal_id = fixture.started(same_failure(&fixture, 1));
    fixture.self_healing_off();

    fixture.coordinator.heal_ended(&heal_id).unwrap();

    let item = queue.only();
    assert_eq!((item.claim, item.done), (None, false));
    assert!(fixture.budget_rows().is_empty());
}

// An end that cannot reach the queue keeps the claim's row; the next heal's end tries again and
// ends it (settled, as its log row says it healed), and the row goes.
#[test]
fn a_claim_whose_end_failed_is_ended_at_the_next_end() {
    let queue = Arc::new(FakeQueue::default());
    let fixture = budgeted_fixture(&queue, "desk");
    fixture.run("r2", facts("deploy", "job2"));
    let heal_id = fixture.started(same_failure(&fixture, 1));
    let healed = HealLogRow {
        at: NOW,
        run: "r1".into(),
        workflow: "build".into(),
        key: SAME_KEY.into(),
        action: "edit".into(),
        outcome: "healed".into(),
        heal_id: Some(heal_id.clone()),
        ..HealLogRow::default()
    };
    fixture
        .store
        .commit(&[HealOp::put_heal(log_key(90), healed.to_json())])
        .unwrap();
    *queue.unreachable.lock().unwrap() = true;

    fixture.coordinator.heal_ended(&heal_id).unwrap();

    assert_eq!(queue.only().claim.as_deref(), Some("desk"));
    assert_eq!(
        fixture.budget_rows(),
        vec![format!("{BUDGET_PREFIX}{heal_id}")]
    );
    assert_eq!(fixture.coordinator.active_heal("build").unwrap(), None);

    *queue.unreachable.lock().unwrap() = false;
    let other = fixture.started(fixture.offer(&alert(
        2,
        "halt",
        "definition:deploy failed:push",
        "r2",
        To::Healer,
    )));
    fixture.coordinator.heal_ended(&other).unwrap();

    let first = queue
        .items
        .lock()
        .unwrap()
        .values()
        .find(|found| found.item == "fixes#1")
        .cloned()
        .unwrap();
    assert_eq!((first.claim, first.done), (None, true));
    assert!(fixture.budget_rows().is_empty());
}

// A failed release at a start is kept too: the row stays until a sweep reaches the queue.
#[test]
fn a_sweep_that_cannot_reach_the_queue_keeps_the_row() {
    let queue = Arc::new(FakeQueue::default());
    let fixture = budgeted_fixture(&queue, "desk");
    let heal_id = fixture.started(same_failure(&fixture, 1));
    *queue.unreachable.lock().unwrap() = true;
    fixture.coordinator.heal_ended(&heal_id).unwrap();

    let swept = fixture.coordinator.sweep_claims().unwrap();
    assert_eq!(swept, Default::default());
    assert_eq!(fixture.budget_rows().len(), 1);

    *queue.unreachable.lock().unwrap() = false;
    let swept = fixture.coordinator.sweep_claims().unwrap();
    assert_eq!(swept.ended, vec![heal_id]);
    assert!(fixture.budget_rows().is_empty());
    assert_eq!(queue.only().claim, None);
}

// The router's filing of a halt and the heal of the same halt file the same stop, so the two
// fold into one fix-queue item.
#[test]
fn a_heal_files_the_stop_the_router_files_for_the_same_alert() {
    let queue = Arc::new(FakeQueue::default());
    let fixture = budgeted_fixture(&queue, "desk");
    let row = alert(1, "halt", SAME_KEY, "r1", To::Healer);
    let routed = crate::router::notices::watcher_stop(&row);

    fixture.started(fixture.offer(&row));

    let items = queue.items.lock().unwrap();
    assert_eq!(
        items.keys().cloned().collect::<Vec<_>>(),
        vec![routed.signature()]
    );
}

/// A claim of `engine` on the item of the same failure of `r1`, made by a process that died
/// before it recorded its heal.
fn crashed_claim(queue: &Arc<FakeQueue>, engine: &str) {
    let mut crashed = FakeBudget {
        queue: queue.clone(),
        engine: engine.into(),
        max_heals: 2,
    };
    let stop = crate::router::notices::alert_stop(Some("r1"), SAME_KEY, "halt");
    assert!(matches!(
        crashed.begin_heal(&stop).unwrap(),
        HealBegin::Allowed { .. }
    ));
}

// The fix queue cannot be reached when the coordinator starts (the hosted settings and the queue
// book are read after it): the start sweeps nothing, and the claim a crash left is released by
// the first due sweep once the budget is ready. After that sweep no other is due.
#[test]
fn a_crash_claim_is_released_once_the_budget_becomes_ready_after_the_start() {
    let queue = Arc::new(FakeQueue::default());
    let fixture = budgeted_fixture(&queue, "desk");
    crashed_claim(&queue, "desk");
    fixture.no_budget_yet();

    let restarted = fixture.another_coordinator();
    restarted.started().unwrap();
    assert!(
        restarted.sweep_claims_due().is_none(),
        "no budget: nothing due"
    );
    assert_eq!(queue.only().claim.as_deref(), Some("desk"));

    fixture.heal_budget(&queue, "desk", 2);
    let swept = restarted.sweep_claims_due().expect("due").unwrap();

    assert_eq!(swept.released, vec!["fixes#1".to_string()]);
    let item = queue.only();
    assert_eq!((item.claim, item.done, item.heals), (None, false, 1));
    assert!(
        restarted.sweep_claims_due().is_none(),
        "swept once: no other due"
    );
}

// A budget that is there but whose queue cannot be listed yet (its queue book not read in) keeps
// the sweep due; the next due sweep that lists it releases the crash's claim.
#[test]
fn a_sweep_whose_queue_is_not_ready_stays_due() {
    let queue = Arc::new(FakeQueue::default());
    let fixture = budgeted_fixture(&queue, "desk");
    crashed_claim(&queue, "desk");
    *queue.unreachable.lock().unwrap() = true;

    let restarted = fixture.another_coordinator();
    restarted.started().unwrap();
    assert_eq!(
        restarted.sweep_claims_due().expect("still due").unwrap(),
        Default::default()
    );
    assert_eq!(queue.only().claim.as_deref(), Some("desk"));

    *queue.unreachable.lock().unwrap() = false;
    let swept = restarted.sweep_claims_due().expect("still due").unwrap();

    assert_eq!(swept.released, vec!["fixes#1".to_string()]);
    assert_eq!(queue.only().claim, None);
    assert!(restarted.sweep_claims_due().is_none());
}

// A due sweep never releases the claim of a heal in progress, and a claim end that fails makes
// the sweep due again, which then ends the claim from its kept row.
#[test]
fn a_due_sweep_keeps_a_live_heals_claim_and_a_failed_end_makes_it_due_again() {
    let queue = Arc::new(FakeQueue::default());
    let fixture = budgeted_fixture(&queue, "desk");
    fixture.no_budget_yet();
    fixture.coordinator.started().unwrap();
    fixture.heal_budget(&queue, "desk", 2);
    let heal_id = fixture.started(same_failure(&fixture, 1));

    let swept = fixture
        .coordinator
        .sweep_claims_due()
        .expect("due")
        .unwrap();
    assert_eq!(swept, Default::default());
    assert_eq!(queue.only().claim.as_deref(), Some("desk"));
    assert!(fixture.coordinator.sweep_claims_due().is_none());

    *queue.unreachable.lock().unwrap() = true;
    fixture.coordinator.heal_ended(&heal_id).unwrap();
    assert_eq!(fixture.budget_rows().len(), 1, "kept for the sweep");
    *queue.unreachable.lock().unwrap() = false;

    let swept = fixture
        .coordinator
        .sweep_claims_due()
        .expect("due again")
        .unwrap();
    assert_eq!(swept.ended, vec![heal_id]);
    assert!(fixture.budget_rows().is_empty());
    assert_eq!(queue.only().claim, None);
}

// A `budget/` row whose item is no `queue#seq` could never be ended: the sweep drops it instead of
// staying due for good.
#[test]
fn a_budget_row_whose_item_cannot_be_parsed_is_dropped_and_the_sweep_is_done() {
    let queue = Arc::new(FakeQueue::default());
    let fixture = budgeted_fixture(&queue, "desk");
    fixture.heal_budget(&queue, "desk", 2);
    for (heal, item) in [("h-1", "not-an-item"), ("h-2", "fixes#x"), ("h-3", "#4")] {
        let mut row = toml::Table::new();
        row.insert("item".into(), item.into());
        row.insert("engine".into(), "desk".into());
        row.insert("run".into(), "heal-claim-1".into());
        fixture.store.rows.lock().unwrap().insert(
            (HEAL_NAMESPACE.to_string(), format!("{BUDGET_PREFIX}{heal}")),
            toml::Value::Table(row),
        );
    }
    assert_eq!(fixture.budget_rows().len(), 3);

    fixture.coordinator.sweep_claims().unwrap();

    assert!(fixture.budget_rows().is_empty());
    assert!(fixture.coordinator.claims_swept());
}

// A stale `budget/` row (its claim ended already, its drop lost) names an earlier claim of this
// engine on the same item a heal in progress claims again: the sweep drops the stale row without
// releasing the later claim, whose own end then releases it.
#[test]
fn a_stale_row_never_releases_a_later_claim_of_the_same_engine() {
    let queue = Arc::new(FakeQueue::default());
    let fixture = budgeted_fixture(&queue, "desk");
    let first = fixture.started(same_failure(&fixture, 1));
    let stale = fixture
        .store
        .get(HEAL_NAMESPACE, &format!("{BUDGET_PREFIX}{first}"));
    fixture.coordinator.heal_ended(&first).unwrap();
    let later = fixture.started(same_failure(&fixture, 2));
    assert_eq!(queue.only().run, "heal-claim-2");
    fixture
        .store
        .commit(&[HealOp::Put {
            namespace: HEAL_NAMESPACE,
            key: format!("{BUDGET_PREFIX}{first}"),
            value: stale.unwrap(),
        }])
        .unwrap();

    let swept = fixture.coordinator.sweep_claims().unwrap();

    assert_eq!(swept.ended, vec![first]);
    assert!(swept.released.is_empty(), "{swept:?}");
    assert_eq!(queue.only().claim.as_deref(), Some("desk"));
    assert_eq!(
        fixture.budget_rows(),
        vec![format!("{BUDGET_PREFIX}{later}")]
    );
    fixture.coordinator.heal_ended(&later).unwrap();
    assert_eq!(queue.only().claim, None);
}

/// A heal of `r1` in progress in workflow `build`, and an alert of the watcher `loop` on `r2` of
/// the same workflow queued behind it, whose alert row is then pruned.
fn queued_loop_alert(fixture: &Fixture) -> (String, AlertRow) {
    fixture.run("r2", facts("build", "job2"));
    let heal_id = fixture.started(same_failure(fixture, 1));
    let row = alert(
        2,
        "loop",
        "loop:the same step again:write",
        "r2",
        To::Healer,
    );
    assert_eq!(fixture.offer(&row), Outcome::Queued);
    fixture
        .store
        .commit(&[HealOp::Delete {
            namespace: SUPERVISION_NAMESPACE,
            key: alert_key(2),
        }])
        .unwrap();
    (heal_id, row)
}

// A queued alert whose row is gone by its release files the stop the router filed for it: its
// queue item recorded the watcher.
#[test]
fn a_queued_alert_whose_row_is_gone_files_the_routers_stop() {
    let queue = Arc::new(FakeQueue::default());
    let fixture = budgeted_fixture(&queue, "desk");
    let (heal_id, row) = queued_loop_alert(&fixture);

    let released = fixture.coordinator.heal_ended(&heal_id).unwrap().unwrap();

    assert!(matches!(released, Outcome::Started { .. }), "{released:?}");
    let routed = crate::router::notices::watcher_stop(&row).signature();
    let items = queue.items.lock().unwrap();
    assert!(items.contains_key(&routed), "{items:?}");
    assert_eq!(items[&routed].claim.as_deref(), Some("desk"));
}

// An item queued before the watcher was recorded, whose alert row is gone, names no watcher: no
// stop is filed under a guessed one and no heal starts.
#[test]
fn a_queued_alert_with_no_known_watcher_files_nothing() {
    let queue = Arc::new(FakeQueue::default());
    let fixture = budgeted_fixture(&queue, "desk");
    let (heal_id, _) = queued_loop_alert(&fixture);
    let key = queue_key("build", 1);
    let mut item =
        QueueItem::from_json(&fixture.store.json(HEAL_NAMESPACE, &key).unwrap()).unwrap();
    assert_eq!(item.watcher.as_deref(), Some("loop"));
    item.watcher = None;
    fixture
        .store
        .commit(&[HealOp::put_heal(key, item.to_json())])
        .unwrap();

    let released = fixture.coordinator.heal_ended(&heal_id).unwrap().unwrap();

    assert!(matches!(released, Outcome::Refused { .. }), "{released:?}");
    assert_eq!(queue.items.lock().unwrap().len(), 1, "nothing new filed");
    assert_eq!(fixture.would_heal.entries().len(), 1);
}
