//! Per-lane pickup: three lanes of the lanes crate's dispatcher over a test host and a fake run
//! engine, the roll coordinator as their definition policy and job hook over a real state writer
//! in a temporary directory, a fake master and an injected clock. Nothing sleeps.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bongos_lanes::{
    JobCommit, JobDefinitionPolicies, JobEngine, JobHooks, Lanes, LanesHost, LanesParts,
    LanesStarted, RunEnd, StartLanes,
};
use bongos_lanes_model::{
    Author, LaneId, LaneState, LaneTable, OpenTodo, PickGraph, PickTask, Problem, TaskState,
};
use bongos_project_repo::{Location, StateApplyHooks, StateStore, StateWriter};
use bongos_project_repo_model::{DefinitionTree, RelPath};
use bongos_supervision_model::FileSet;
use bongos_supervision_model::compat::{Kind, Mark};
use bongos_supervision_model::roll::{
    CanaryState, JsonRow, LaneCommit, MarkRow, RerunRow, Restart, SetBy, StopRow, lane_key,
    mark_key,
};
use bongos_supervision_model::snapshot::Timestamp;
use bongos_unattended::{VerificationEvent, VerificationEvents};
use bongos_work_model::PersonAtKeyboard;
use bongos_work_model::commands::Context as WorkContext;
use bongos_workflow::{Refusal, RunId, RunStatus, StartRequest, StartSubject, WorkflowEvent};
use bongos_workflow_model::FailureClass;
use gpui::{App, TestAppContext};
use tempfile::TempDir;

use crate::core::heal_hub::HealHubGlobal;
use crate::core::heal_store::{HealOp, HealStore, StateWriterHealStore};
use crate::core::rerun::{HealRerunEngine, HealRoll, RerunCommit, RetryRefusal};
use crate::core::run_facts::RunFacts;
use crate::core::run_facts::RunFactsSource;
use crate::roll::roll_coordinator::{
    HandStartedRuns, Landing, LandingDetails, PASSED_VERIFICATION_OFF, PASSED_VERIFIED, RollAlerts,
    RollCoordinator, RollJobHook, RollLanes, RollNotices, RollPolicy, RollRepo, RollSeams,
    VerificationLog, WriterLanes, install_roll, install_roll_seams,
};
use crate::roll::roll_error::RollError;
use crate::roll::roll_rollout::Agreement;
use crate::supervision_settings::RollSettings;

pub(crate) const PROJECT: &str = "project-1";
pub(crate) const NOW: Timestamp = 1_000_000;
const DISPATCHER_RUN: &str = "dispatcher-run";
pub(crate) const PROMPT: &str = "workflows/w/prompts/work.md";
pub(crate) const DEFINITION: &str = "workflows/w/workflow.toml";
const PROFILE: &str = "profiles/desk/profile.toml";
const ROUTING: &str = "routing/routing.toml";
pub(crate) const LIVE_PROMPTS: &str = "live = [\"workflows/*/prompts/**\"]\n";

/// Master: landings in order, each with its files before and after.
#[derive(Default)]
pub(crate) struct FakeRepo {
    landings: Mutex<Vec<(Landing, LandingDetails)>>,
}

impl FakeRepo {
    /// Lands `c<seq>` changing `files` (path, before, after), with `message` (its trailers).
    pub(crate) fn land(
        &self,
        files: &[(&str, Option<&str>, &str)],
        declaration: &str,
        message: &str,
    ) {
        let mut landings = self.landings.lock().unwrap();
        let seq = landings.len() as u64 + 1;
        let mut before = FileSet::default();
        let mut after = FileSet::default();
        for tree in [&mut before, &mut after] {
            tree.insert("supervision/compatibility.toml", declaration);
        }
        for (path, old, new) in files {
            if let Some(old) = old {
                before.insert(*path, *old);
            }
            after.insert(*path, *new);
        }
        landings.push((
            Landing {
                seq,
                commit: format!("c{seq}"),
                change_id: format!("change-{seq}"),
                subject: format!("change {seq}"),
            },
            LandingDetails {
                message: format!("change {seq}\n\n{message}"),
                files: files.iter().map(|(path, _, _)| path.to_string()).collect(),
                before,
                after,
                landed_at: NOW + seq as Timestamp,
            },
        ));
    }
}

impl RollRepo for FakeRepo {
    fn master(&self) -> Option<String> {
        self.landings
            .lock()
            .unwrap()
            .last()
            .map(|(landing, _)| landing.commit.clone())
    }

    fn landings(&self) -> Result<Vec<Landing>, RollError> {
        Ok(self
            .landings
            .lock()
            .unwrap()
            .iter()
            .map(|(landing, _)| landing.clone())
            .collect())
    }

    fn details(&self, landing: &Landing) -> Result<LandingDetails, RollError> {
        self.landings
            .lock()
            .unwrap()
            .iter()
            .find(|(each, _)| each.seq == landing.seq)
            .map(|(_, details)| details.clone())
            .ok_or_else(|| RollError::History(anyhow::anyhow!("no landing {}", landing.commit)))
    }
}

#[derive(Default)]
pub(crate) struct FakeRuns {
    pub(crate) facts: Mutex<BTreeMap<String, RunFacts>>,
    /// The runs whose success-end checks ran.
    verified: Mutex<BTreeSet<String>>,
    alerts: Mutex<Vec<(String, String, String)>>,
    /// The asks a person was told of.
    pub(crate) asks: Mutex<Vec<StopRow>>,
    /// The waits of agreed asks a person was told of.
    pub(crate) waits: Mutex<Vec<StopRow>>,
    /// The rerun notes: (run, note).
    pub(crate) notes: Mutex<Vec<(String, String)>>,
    /// The reruns: (run, commit).
    pub(crate) reruns: Mutex<Vec<(String, String)>>,
    /// Every rerun is refused while set.
    pub(crate) refuse: Mutex<bool>,
    /// The live hand-started runs.
    pub(crate) hand_started: Mutex<Vec<String>>,
}

impl RollNotices for FakeRuns {
    fn ask(&self, _project: &str, row: &StopRow) {
        self.asks.lock().unwrap().push(row.clone());
    }

    fn rerun_note(&self, _project: &str, row: &RerunRow, note: &str) {
        self.notes
            .lock()
            .unwrap()
            .push((row.run.clone(), note.to_string()));
    }

    fn waiting(&self, _project: &str, row: &StopRow) {
        self.waits.lock().unwrap().push(row.clone());
    }
}

impl HandStartedRuns for FakeRuns {
    fn live(&self, _project: &str) -> Vec<String> {
        self.hand_started.lock().unwrap().clone()
    }
}

impl HealRerunEngine for FakeRuns {
    fn retry_fresh_at(
        &self,
        _project: &str,
        run: &str,
        _failure_key: &str,
        commit: &str,
    ) -> Result<(), RetryRefusal> {
        if *self.refuse.lock().unwrap() {
            return Err(RetryRefusal {
                reason: format!("{run} is refused in this test"),
                restart: false,
            });
        }
        self.reruns
            .lock()
            .unwrap()
            .push((run.to_string(), commit.to_string()));
        Ok(())
    }
}

impl RunFactsSource for FakeRuns {
    fn facts(&self, _project: &str, run_id: &str) -> Option<RunFacts> {
        self.facts.lock().unwrap().get(run_id).cloned()
    }
}

impl VerificationLog for FakeRuns {
    fn ran(&self, _project: &str, run: &str) -> bool {
        self.verified.lock().unwrap().contains(run)
    }
}

impl RollAlerts for FakeRuns {
    fn healer(&self, _project: &str, run: &str, key: &str, text: &str) {
        self.alerts
            .lock()
            .unwrap()
            .push((run.to_string(), key.to_string(), text.to_string()));
    }
}

/// Lanes with no dispatcher, for the tests of the coordinator alone.
pub(crate) struct NoLanes(usize);

impl RollLanes for NoLanes {
    fn lane_count(&self) -> Result<usize, RollError> {
        Ok(self.0)
    }

    fn table_commit(&self) -> Option<String> {
        None
    }

    fn has_job(&self, _lane: &str) -> bool {
        false
    }
}

pub(crate) fn writer(root: &TempDir) -> Arc<StateWriter> {
    let folder = root.path().join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let location = Location {
        id: PROJECT.to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    };
    Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap())
}

pub(crate) struct Roll {
    pub(crate) repo: Arc<FakeRepo>,
    pub(crate) runs: Arc<FakeRuns>,
    pub(crate) store: Arc<dyn HealStore>,
    pub(crate) coordinator: Arc<RollCoordinator>,
    pub(crate) automatic: Arc<Mutex<bool>>,
}

pub(crate) fn roll_over(
    store: Arc<dyn HealStore>,
    repo: Arc<FakeRepo>,
    lanes: Arc<dyn RollLanes>,
    runs: Arc<FakeRuns>,
) -> Roll {
    roll_switched(true, store, repo, lanes, runs)
}

/// [`roll_over`] with supervision switched on or off.
fn roll_switched(
    on: bool,
    store: Arc<dyn HealStore>,
    repo: Arc<FakeRepo>,
    lanes: Arc<dyn RollLanes>,
    runs: Arc<FakeRuns>,
) -> Roll {
    let automatic = Arc::new(Mutex::new(true));
    let setting = automatic.clone();
    let coordinator = Arc::new(RollCoordinator::new(
        PROJECT,
        store.clone(),
        RollSeams {
            enabled: Arc::new(move || on),
            settings: Arc::new(move || RollSettings {
                canary_jobs: 1,
                automatic: *setting.lock().unwrap(),
            }),
            repo: repo.clone(),
            lanes,
            runs: runs.clone(),
            verification: runs.clone(),
            alerts: runs.clone(),
            notices: runs.clone(),
            hand_started: runs.clone(),
            rerun: runs.clone(),
        },
        Arc::new(|| NOW),
    ));
    Roll {
        repo,
        runs,
        store,
        coordinator,
        automatic,
    }
}

/// A coordinator over a fresh state writer, master at `c1`, with `lanes` lanes and no
/// dispatcher.
pub(crate) fn bare_roll(root: &TempDir, lanes: usize) -> Roll {
    let repo = Arc::new(FakeRepo::default());
    repo.land(&[("plan.md", None, "plan")], "", "");
    let store: Arc<dyn HealStore> = Arc::new(StateWriterHealStore(writer(root)));
    let roll = roll_over(store, repo, Arc::new(NoLanes(lanes)), Arc::default());
    roll.coordinator.started().unwrap();
    roll
}

pub(crate) fn safe() -> &'static str {
    "Bongos-Author-Kind: person\nBongos-Author: kim\nBongos-Compatibility: safe; prompt wording only"
}

pub(crate) fn use_of(answer: JobCommit) -> String {
    match answer {
        JobCommit::Use(commit) => commit,
        other => panic!("expected Use, got {other:?}"),
    }
}

// --- The dispatcher bench ---

pub(crate) struct TestHost {
    pub(crate) graph: RefCell<PickGraph>,
    /// Each commit the lane table was read at.
    pub(crate) tables: RefCell<Vec<String>>,
}

impl LanesHost for TestHost {
    fn project_id(&self) -> String {
        PROJECT.to_string()
    }

    fn is_repository_project(&self) -> bool {
        true
    }

    fn lane_table(&self, commit: &str) -> Result<LaneTable, String> {
        self.tables.borrow_mut().push(commit.to_string());
        bongos_lanes_model::parse("schema = 1\n[[kind]]\nname = \"build\"\ncount = 3\n")
            .map_err(|error| error.message)
    }

    fn check_locations(
        &self,
        _table: &LaneTable,
        _lanes: &[LaneId],
        _cx: &App,
    ) -> Result<(), Vec<Problem>> {
        Ok(())
    }

    fn graph(&self, _cx: &App) -> Option<PickGraph> {
        Some(self.graph.borrow().clone())
    }

    fn host_id(&self) -> String {
        "this-host".to_string()
    }

    fn host_live(&self, _host: &str) -> bool {
        false
    }

    fn now(&self) -> String {
        "2026-03-01T10:00:00Z".to_string()
    }

    fn reevaluate_interval(&self, _cx: &App) -> Duration {
        Duration::from_secs(3600)
    }
}

type Observer = Box<dyn Fn(&WorkflowEvent, &mut App)>;

#[derive(Default)]
pub(crate) struct FakeEngine {
    status: RefCell<BTreeMap<String, (String, RunStatus)>>,
    observers: RefCell<Vec<Rc<Observer>>>,
    pub(crate) cancels: Cell<usize>,
    /// The next lane job's start is refused (its lane halts).
    pub(crate) refuse_next: Cell<bool>,
}

impl JobEngine for FakeEngine {
    fn start(&self, request: StartRequest, _cx: &mut App) -> Result<RunId, Refusal> {
        if matches!(request.subject, StartSubject::Project { .. }) && request.run_id.is_none() {
            return Ok(DISPATCHER_RUN.to_string());
        }
        if self.refuse_next.replace(false) {
            return Err(Refusal::new(
                bongos_workflow::RefusalKind::Unsupported,
                "refused in this test",
                "",
            ));
        }
        let run = request.run_id.clone().unwrap();
        self.status.borrow_mut().insert(
            run.clone(),
            (request.workflow.unwrap_or_default(), RunStatus::Running),
        );
        Ok(run)
    }

    fn knows(&self, run: &str) -> bool {
        self.status.borrow().contains_key(run)
    }

    fn has_record(&self, run: &str, _cx: &App) -> bool {
        self.knows(run)
    }

    fn run_status(&self, run: &str) -> Option<RunStatus> {
        self.status.borrow().get(run).map(|(_, status)| *status)
    }

    fn active_runs_of(&self, workflow: &str) -> Vec<RunId> {
        self.status
            .borrow()
            .iter()
            .filter(|(_, (name, status))| name == workflow && status.is_active())
            .map(|(run, _)| run.clone())
            .collect()
    }

    fn instance_limit(&self, _workflow: &str) -> Option<u32> {
        None
    }

    fn observe(&self, f: Observer, _cx: &mut App) {
        self.observers.borrow_mut().push(Rc::new(f));
    }

    fn end_dispatcher(&self, _run: &str, _end: RunEnd, _note: &str, _cx: &mut App) {}

    fn cancel_run(&self, run: &str, _cx: &mut App) -> Result<(), String> {
        self.cancels.set(self.cancels.get() + 1);
        Err(format!("run {run} is not cancelled in these tests"))
    }

    fn interrupted(&self, _run: &str) -> bool {
        false
    }

    fn resume_run(&self, run: &str, _cx: &mut App) -> Result<(), String> {
        Err(format!("run {run} is not interrupted"))
    }

    fn interrupt_run(&self, _run: &str, _cx: &mut App) {}
}

impl FakeEngine {
    pub(crate) fn set(&self, run: &str, status: RunStatus, cx: &mut App) {
        if let Some(entry) = self.status.borrow_mut().get_mut(run) {
            entry.1 = status;
        }
        let event = WorkflowEvent::Changed {
            run: run.to_string(),
            task_id: String::new(),
            state: status,
        };
        let observers: Vec<Rc<Observer>> = self.observers.borrow().clone();
        for observer in observers {
            observer(&event, cx);
        }
    }
}

pub(crate) fn leaf(id: &str) -> PickTask {
    let mut task = PickTask::leaf(id);
    task.open_todo = Some(OpenTodo {
        index: 0,
        name: "implement".to_string(),
        workflow: Some("w".to_string()),
    });
    task
}

pub(crate) fn definitions() -> DefinitionTree {
    DefinitionTree::parse_files(vec![
        (
            RelPath::new("project.toml").unwrap(),
            b"schema = 1\nid = \"p\"\ntitle = \"P\"\n".to_vec(),
        ),
        (
            RelPath::new("task.toml").unwrap(),
            b"schema = 1\nid = \"top\"\ngoal = \"top\"\nkind = \"other\"\ncreated = 2026-01-01T10:00:00Z\n"
                .to_vec(),
        ),
    ])
    .unwrap()
}

/// Three lanes over the roll coordinator, with nine tasks to work on and master at `c1`.
pub(crate) struct Bench {
    _root: TempDir,
    pub(crate) writer: Arc<StateWriter>,
    pub(crate) host: Rc<TestHost>,
    pub(crate) engine: Rc<FakeEngine>,
    pub(crate) lanes: Rc<Lanes>,
    pub(crate) roll: Roll,
    pub(crate) started: Option<LanesStarted>,
}

impl Bench {
    pub(crate) fn new(cx: &mut TestAppContext) -> Self {
        let root = TempDir::new().unwrap();
        let writer = writer(&root);
        writer
            .transact(|tx| tx.set_verified_commit("c1", Arc::new(definitions())))
            .unwrap();
        let repo = Arc::new(FakeRepo::default());
        repo.land(&[("plan.md", None, "plan")], LIVE_PROMPTS, "");
        let roll = roll_over(
            Arc::new(StateWriterHealStore(writer.clone())),
            repo,
            Arc::new(WriterLanes(writer.clone())),
            Arc::default(),
        );
        roll.coordinator.started().unwrap();
        let ids = ["a", "b", "c", "d", "e", "f", "g", "h", "i"];
        let tasks: Vec<PickTask> = ids.iter().map(|id| leaf(id)).collect();
        let top = tasks.iter().map(|task| task.id.clone()).collect();
        let host = Rc::new(TestHost {
            graph: RefCell::new(PickGraph::new(top, tasks)),
            tables: RefCell::default(),
        });
        let engine = Rc::new(FakeEngine::default());
        let lanes = Rc::new(Lanes::new(LanesParts {
            host: host.clone(),
            engine: engine.clone(),
            policy: Rc::new(RollPolicy(roll.coordinator.clone())),
            writer: writer.clone(),
        }));
        let failed = roll.coordinator.clone();
        cx.update(|cx| {
            engine.observe(
                Box::new(move |event: &WorkflowEvent, _cx: &mut App| {
                    if let WorkflowEvent::Changed {
                        run,
                        state: RunStatus::Failed,
                        ..
                    } = event
                    {
                        failed.run_failed(run).unwrap();
                    }
                }),
                cx,
            )
        });
        let hook = Arc::new(RollJobHook(roll.coordinator.clone()));
        let coordinator = roll.coordinator.clone();
        cx.update(|cx| {
            JobHooks::register(hook, cx);
            VerificationEvents::subscribe(
                Rc::new(move |event: &VerificationEvent, _cx: &mut App| {
                    let VerificationEvent::Passed {
                        lane: Some(lane),
                        definition_commit,
                        ..
                    } = event
                    else {
                        return;
                    };
                    coordinator
                        .verification_passed(lane, definition_commit.as_deref())
                        .unwrap();
                }),
                cx,
            );
        });
        Bench {
            _root: root,
            writer,
            host,
            engine,
            lanes,
            roll,
            started: None,
        }
    }

    pub(crate) async fn start(&mut self, cx: &mut TestAppContext) {
        self.start_with(None, None, cx).await;
    }

    /// Starts the lanes with `bound` and the unattended choice `unattended`.
    pub(crate) async fn start_with(
        &mut self,
        bound: Option<bongos_lanes_model::PickBound>,
        unattended: Option<bool>,
        cx: &mut TestAppContext,
    ) {
        let request = StartLanes {
            bound,
            max_jobs: None,
            unattended,
            only_kind: None,
            by: Author::Person("kim".to_string()),
        };
        let task = cx.update(|cx| self.lanes.start(request, cx));
        self.started = Some(task.await.unwrap());
        cx.run_until_parked();
    }

    /// Lands a change on master and tells the dispatcher.
    pub(crate) fn land(
        &self,
        files: &[(&str, Option<&str>, &str)],
        declaration: &str,
        message: &str,
        cx: &mut TestAppContext,
    ) -> String {
        self.roll.repo.land(files, declaration, message);
        let master = self.roll.repo.master().unwrap();
        self.roll.coordinator.verified_commit_changed().unwrap();
        let dispatcher = self.started.as_ref().unwrap().dispatcher.clone().unwrap();
        cx.update(|cx| dispatcher.verified_commit_changed(master.clone(), cx));
        cx.run_until_parked();
        master
    }

    pub(crate) fn state(&self) -> bongos_lanes_model::LanesState {
        self.writer.read(bongos_lanes::read_state).unwrap()
    }

    /// Each lane's job: (lane, run, task, commit).
    pub(crate) fn jobs(&self) -> Vec<(String, String, String, String)> {
        self.state()
            .lanes
            .iter()
            .filter_map(|(id, lane)| {
                let job = lane.job.as_ref()?;
                let task = match &job.subject {
                    bongos_lanes_model::RunSubject::Task(task) => task.0.clone(),
                    bongos_lanes_model::RunSubject::Other(other) => other.clone(),
                };
                Some((
                    id.to_string(),
                    job.run_id.clone(),
                    task,
                    job.definition_commit.clone().unwrap_or_default(),
                ))
            })
            .collect()
    }

    pub(crate) fn job_of(&self, lane: &str) -> (String, String, String) {
        let (_, run, task, commit) = self
            .jobs()
            .into_iter()
            .find(|(id, ..)| id == lane)
            .unwrap_or_else(|| panic!("lane {lane} has no job: {:?}", self.jobs()));
        (run, task, commit)
    }

    pub(crate) fn commit_of(&self, lane: &str) -> String {
        self.job_of(lane).2
    }

    /// The job of `lane` ends with `status`; its task is done when it succeeded.
    pub(crate) fn end(&self, lane: &str, status: RunStatus, cx: &mut TestAppContext) {
        let (run, task, _) = self.job_of(lane);
        if status == RunStatus::Succeeded {
            let mut graph = self.host.graph.borrow_mut();
            let top = graph.top().to_vec();
            let mut tasks: Vec<PickTask> = graph.walk().cloned().collect();
            for each in &mut tasks {
                if each.id.0 == task {
                    each.state = TaskState::Done;
                    each.open_todo = None;
                }
            }
            *graph = PickGraph::new(top, tasks);
        }
        cx.update(|cx| self.engine.set(&run, status, cx));
        cx.run_until_parked();
    }

    pub(crate) fn assert_nothing_stopped(&self) {
        assert_eq!(self.engine.cancels.get(), 0, "no job was cancelled");
        for (id, lane) in &self.state().lanes {
            assert!(
                !matches!(lane.state, LaneState::Stopped) && lane.stop_requested.is_none(),
                "lane {id} was stopped: {lane:?}"
            );
        }
    }
}

pub(crate) const LANES: [&str; 3] = ["build-1", "build-2", "build-3"];

/// A marked prompt change lands while every lane runs a job on `c1`: the first lane to finish
/// takes it as the canary; the second to finish keeps `c1`.
async fn marked_prompt_change_reaches_the_canary(cx: &mut TestAppContext) -> (Bench, String) {
    let mut bench = Bench::new(cx);
    bench.start(cx).await;
    for lane in LANES {
        assert_eq!(bench.commit_of(lane), "c1");
    }
    // Undeclared, so only its safe mark makes it roll.
    let c2 = bench.land(&[(PROMPT, Some("old"), "new")], "", safe(), cx);
    assert_eq!(c2, "c2");
    let change = bench.roll.coordinator.changes().unwrap().pop().unwrap();
    assert_eq!((change.kind, change.mark), (Kind::Marked, Mark::Safe));
    assert_eq!(
        change.set_by,
        SetBy {
            kind: "person".into(),
            name: "kim".into()
        }
    );
    // Running lanes keep their job.
    for lane in LANES {
        assert_eq!(bench.commit_of(lane), "c1");
    }

    bench.end("build-1", RunStatus::Succeeded, cx);
    assert_eq!(bench.commit_of("build-1"), "c2", "the canary takes it");
    let canary = bench.roll.coordinator.canary().unwrap().unwrap();
    assert_eq!(
        (canary.lane.as_str(), canary.seq, canary.state),
        ("build-1", 2, CanaryState::Probing)
    );
    bench.end("build-2", RunStatus::Succeeded, cx);
    assert_eq!(
        bench.commit_of("build-2"),
        "c1",
        "the others keep the old commit"
    );
    assert_eq!(bench.commit_of("build-3"), "c1");
    (bench, c2)
}

#[gpui::test]
async fn a_marked_prompt_change_rolls_after_the_canary_passes_verification(
    cx: &mut TestAppContext,
) {
    let (bench, c2) = marked_prompt_change_reaches_the_canary(cx).await;
    let (canary_run, ..) = bench.job_of("build-1");
    bench
        .roll
        .runs
        .verified
        .lock()
        .unwrap()
        .insert(canary_run.clone());
    cx.update(|cx| {
        VerificationEvents::emit(
            &VerificationEvent::Passed {
                run: canary_run.clone(),
                lane: Some("build-1".into()),
                definition_commit: Some(c2.clone()),
            },
            cx,
        )
    });
    let canary = bench.roll.coordinator.canary().unwrap().unwrap();
    assert_eq!(canary.state, CanaryState::Passed);
    assert_eq!(canary.note, PASSED_VERIFIED);
    assert_eq!(bench.roll.coordinator.fleet().unwrap().unwrap().commit, c2);
    // The canary's job ends: its verified success does not count twice.
    bench.end("build-1", RunStatus::Succeeded, cx);
    assert_eq!(bench.roll.coordinator.canary().unwrap().unwrap().passes, 1);

    // The others take it at their next job.
    bench.end("build-2", RunStatus::Succeeded, cx);
    bench.end("build-3", RunStatus::Succeeded, cx);
    for lane in LANES {
        assert_eq!(bench.commit_of(lane), c2, "{lane}");
    }
    bench.assert_nothing_stopped();
}

#[gpui::test]
async fn with_verification_off_the_canarys_succeeded_end_is_the_pass(cx: &mut TestAppContext) {
    let (bench, c2) = marked_prompt_change_reaches_the_canary(cx).await;
    // No Verifying event for the canary's run: its success end counts.
    bench.end("build-1", RunStatus::Succeeded, cx);
    let canary = bench.roll.coordinator.canary().unwrap().unwrap();
    assert_eq!(canary.state, CanaryState::Passed);
    assert_eq!(canary.note, PASSED_VERIFICATION_OFF);
    assert_eq!(bench.roll.coordinator.fleet().unwrap().unwrap().commit, c2);
    bench.end("build-3", RunStatus::Succeeded, cx);
    assert_eq!(bench.commit_of("build-3"), c2);
    bench.assert_nothing_stopped();
}

#[gpui::test]
async fn a_succeeded_job_whose_verification_ran_does_not_pass_the_canary(cx: &mut TestAppContext) {
    let (bench, _) = marked_prompt_change_reaches_the_canary(cx).await;
    let (canary_run, ..) = bench.job_of("build-1");
    // Verification ran and did not pass: no `Passed` event.
    bench.roll.runs.verified.lock().unwrap().insert(canary_run);
    bench.end("build-1", RunStatus::Succeeded, cx);
    let canary = bench.roll.coordinator.canary().unwrap().unwrap();
    assert_eq!((canary.state, canary.passes), (CanaryState::Probing, 0));
    bench.end("build-3", RunStatus::Succeeded, cx);
    assert_eq!(bench.commit_of("build-3"), "c1");
}

#[gpui::test]
async fn a_canary_definition_failure_holds_the_change_and_alerts_the_healer(
    cx: &mut TestAppContext,
) {
    let (bench, _) = marked_prompt_change_reaches_the_canary(cx).await;
    let (canary_run, ..) = bench.job_of("build-1");
    bench.roll.runs.facts.lock().unwrap().insert(
        canary_run.clone(),
        RunFacts {
            workflow: "w".into(),
            failure_key: Some("definition:bad prompt".into()),
            failure_class: Some(FailureClass::Definition),
            lane: Some("build-1".into()),
            ..RunFacts::default()
        },
    );
    bench.end("build-1", RunStatus::Failed, cx);
    let canary = bench.roll.coordinator.canary().unwrap().unwrap();
    assert_eq!(canary.state, CanaryState::Held);
    assert_eq!(
        bench.roll.coordinator.fleet().unwrap().unwrap().commit,
        "c1",
        "the fleet stays on the last passed commit"
    );
    let alerts = bench.roll.runs.alerts.lock().unwrap().clone();
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0].0, canary_run);
    assert_eq!(alerts[0].1, "canary:w:definition:bad prompt");

    bench.end("build-3", RunStatus::Succeeded, cx);
    assert_eq!(bench.commit_of("build-3"), "c1");
    bench.assert_nothing_stopped();

    // A newer change that is not live releases it: the canary probes again.
    bench.land(&[(PROMPT, Some("new"), "newer")], "", safe(), cx);
    assert_eq!(bench.roll.coordinator.canary().unwrap(), None);
}

#[gpui::test]
async fn an_unmarked_change_in_the_range_stops_the_walk_and_a_live_path_applies(
    cx: &mut TestAppContext,
) {
    let mut bench = Bench::new(cx);
    bench.start(cx).await;
    let c2 = bench.land(&[(PROMPT, Some("old"), "new")], LIVE_PROMPTS, "", cx);
    let c3 = bench.land(
        &[(DEFINITION, Some("a = 1"), "a = 2")],
        LIVE_PROMPTS,
        "",
        cx,
    );
    let kinds: Vec<Kind> = bench
        .roll
        .coordinator
        .changes()
        .unwrap()
        .iter()
        .map(|row| row.kind)
        .collect();
    assert_eq!(kinds, [Kind::Live, Kind::StopFirst]);
    let stop = bench.roll.coordinator.changes().unwrap().pop().unwrap();
    assert_eq!(stop.commit, c3);
    assert!(stop.reason.contains("not declared live"), "{}", stop.reason);

    bench.end("build-2", RunStatus::Succeeded, cx);
    assert_eq!(
        bench.commit_of("build-2"),
        c2,
        "the live change applies at the next job"
    );
    bench.assert_nothing_stopped();
}

#[gpui::test]
async fn a_live_lane_count_change_is_adopted_by_the_lane_table_with_no_stop(
    cx: &mut TestAppContext,
) {
    let mut bench = Bench::new(cx);
    bench.start(cx).await;
    let profile =
        |count: u32| format!("schema = 1\nname = \"desk\"\n\n[lanes.build]\ncount = {count}\n");
    let (old, new) = (profile(2), profile(3));
    let c2 = bench.land(&[(PROFILE, Some(old.as_str()), new.as_str())], "", "", cx);
    let row = bench.roll.coordinator.changes().unwrap().pop().unwrap();
    assert_eq!(row.kind, Kind::Live);
    assert!(row.reason.contains("live"), "{}", row.reason);
    let status = bench.lanes.status().unwrap();
    assert_eq!(status.table_commit.as_deref(), Some(c2.as_str()));
    assert_eq!(status.table_wait, None);

    // A lane table change waits for the stop-first rollout; the lane table stays.
    bench.land(&[("lanes/lanes.toml", Some("a"), "b")], "", "", cx);
    let status = bench.lanes.status().unwrap();
    assert_eq!(status.table_commit.as_deref(), Some(c2.as_str()));
    assert_eq!(
        bench.roll.coordinator.commit_for_job(None, "c3"),
        JobCommit::Use(c2),
        "never stop-first for the lane table"
    );
    bench.assert_nothing_stopped();
}

#[test]
fn a_profile_change_is_classified_per_value() {
    let root = TempDir::new().unwrap();
    let roll = bare_roll(&root, 3);
    let base =
        "schema = 1\nname = \"desk\"\n\n[drives.fast]\nmount = \"/mnt/a\"\n\n[values]\njobs = 4\n";
    let live = base.replace("jobs = 4", "jobs = 8");
    let stop = base.replace("/mnt/a", "/mnt/b");
    roll.repo
        .land(&[(PROFILE, Some(base), live.as_str())], "", "");
    roll.repo
        .land(&[(PROFILE, Some(base), stop.as_str())], "", "");
    roll.coordinator.verified_commit_changed().unwrap();
    let rows = roll.coordinator.changes().unwrap();
    assert_eq!(rows[0].kind, Kind::Live);
    assert_eq!(rows[0].reason, "every file is live or outside the roll");
    assert!(
        rows[0].files[0].reason.contains("values.jobs"),
        "{:?}",
        rows[0].files
    );
    assert_eq!(rows[1].kind, Kind::StopFirst);
    assert!(
        rows[1].reason.contains("drives.fast.mount"),
        "{}",
        rows[1].reason
    );
}

#[test]
fn a_routing_change_declared_live_reaches_the_next_step_and_an_unmarked_one_waits() {
    let root = TempDir::new().unwrap();
    let roll = bare_roll(&root, 3);
    let declared = "live = [\"routing/**\"]\n";
    roll.repo.land(&[(ROUTING, Some("a"), "b")], declared, "");
    assert_eq!(roll.coordinator.routing_commit(ROUTING), Some("c2".into()));
    roll.repo.land(&[(ROUTING, Some("b"), "c")], "", "");
    roll.repo
        .land(&[(PROMPT, Some("b"), "c")], LIVE_PROMPTS, "");
    assert_eq!(roll.coordinator.routing_commit(ROUTING), Some("c2".into()));
    let kinds: Vec<Kind> = roll
        .coordinator
        .changes()
        .unwrap()
        .iter()
        .map(|row| row.kind)
        .collect();
    assert_eq!(kinds, [Kind::Live, Kind::StopFirst, Kind::Live]);
}

#[test]
fn first_use_takes_master_and_a_lane_with_no_row_takes_the_fleet() {
    let root = TempDir::new().unwrap();
    let repo = Arc::new(FakeRepo::default());
    repo.land(&[("plan.md", None, "plan")], "", "");
    let store: Arc<dyn HealStore> = Arc::new(StateWriterHealStore(writer(&root)));
    let roll = roll_over(store, repo, Arc::new(NoLanes(3)), Arc::default());
    // No record at all: master, and the first start records it as the fleet commit.
    assert_eq!(
        use_of(roll.coordinator.commit_for_job(Some("build-1"), "c1")),
        "c1"
    );
    assert_eq!(roll.coordinator.fleet().unwrap().unwrap().commit, "c1");

    roll.repo.land(&[(DEFINITION, Some("a"), "b")], "", "");
    roll.coordinator.verified_commit_changed().unwrap();
    // A lane with no row (a new one) takes the fleet commit: the undeclared path is stop-first.
    assert_eq!(
        use_of(roll.coordinator.commit_for_job(Some("build-9"), "c2")),
        "c1"
    );
    let rows = roll.store.scan("roll", &lane_key("build-9")).unwrap();
    assert_eq!(rows.len(), 1, "each Use is recorded");
}

#[test]
fn with_one_lane_the_canary_rule_has_no_effect() {
    let root = TempDir::new().unwrap();
    let roll = bare_roll(&root, 1);
    roll.repo.land(&[(PROMPT, Some("a"), "b")], "", safe());
    roll.coordinator.verified_commit_changed().unwrap();
    assert_eq!(
        use_of(roll.coordinator.commit_for_job(Some("build-1"), "c2")),
        "c2"
    );
    assert_eq!(roll.coordinator.canary().unwrap(), None);
}

#[test]
fn a_crash_between_a_landing_and_its_row_is_reconciled_at_start() {
    let root = TempDir::new().unwrap();
    let roll = bare_roll(&root, 3);
    roll.repo
        .land(&[(PROMPT, Some("a"), "b")], LIVE_PROMPTS, "");
    // The writer died before the event was handled; a new one starts.
    let again = roll_over(
        roll.store.clone(),
        roll.repo.clone(),
        Arc::new(NoLanes(3)),
        Arc::default(),
    );
    assert_eq!(again.coordinator.started().unwrap(), [2]);
    let rows = again.coordinator.changes().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].commit.as_str(), rows[0].kind), ("c2", Kind::Live));
    // Nothing twice.
    assert!(again.coordinator.started().unwrap().is_empty());
}

#[test]
fn a_persons_mark_row_wins_over_the_commits_mark() {
    let root = TempDir::new().unwrap();
    let roll = bare_roll(&root, 3);
    roll.repo.land(&[(PROMPT, Some("a"), "b")], "", "");
    roll.coordinator.verified_commit_changed().unwrap();
    assert_eq!(roll.coordinator.changes().unwrap()[0].kind, Kind::StopFirst);
    let mark = MarkRow {
        mark: Mark::Safe,
        reason: "wording".into(),
        by: SetBy {
            kind: "person".into(),
            name: "kim".into(),
        },
        at: NOW,
    };
    roll.store
        .commit(&[HealOp::put_roll(mark_key(2), mark.to_json())])
        .unwrap();
    roll.coordinator.verified_commit_changed().unwrap();
    let row = roll.coordinator.changes().unwrap()[0].clone();
    assert_eq!((row.kind, row.mark), (Kind::Marked, Mark::Safe));
    assert_eq!(row.reason, "marked safe: wording");
    assert_eq!(row.set_by.name, "kim");
}

#[test]
fn automatic_off_advances_only_to_the_applied_commit() {
    let root = TempDir::new().unwrap();
    let roll = bare_roll(&root, 3);
    *roll.automatic.lock().unwrap() = false;
    roll.repo
        .land(&[(PROMPT, Some("a"), "b")], LIVE_PROMPTS, "");
    roll.coordinator.verified_commit_changed().unwrap();
    assert_eq!(
        use_of(roll.coordinator.commit_for_job(Some("build-1"), "c2")),
        "c1"
    );
    let upto = bongos_supervision_model::roll::CommitAt {
        commit: "c2".into(),
        seq: 2,
        at: NOW,
    };
    roll.store
        .commit(&[HealOp::put_roll("applied_upto".into(), upto.to_json())])
        .unwrap();
    assert_eq!(
        use_of(roll.coordinator.commit_for_job(Some("build-1"), "c2")),
        "c2"
    );
}

#[test]
fn a_rerun_walks_like_a_job_and_may_make_its_lane_the_canary() {
    let root = TempDir::new().unwrap();
    let roll = bare_roll(&root, 3);
    roll.repo.land(&[(PROMPT, Some("a"), "b")], "", safe());
    roll.repo.land(&[(DEFINITION, Some("a"), "b")], "", "");
    assert_eq!(
        roll.coordinator.commit_for_rerun(PROJECT, Some("build-2")),
        RerunCommit::Use("c2".into())
    );
    assert_eq!(roll.coordinator.canary().unwrap().unwrap().lane, "build-2");
    assert_eq!(
        roll.coordinator.commit_for_rerun(PROJECT, None),
        RerunCommit::Use("c3".into())
    );
    assert!(roll.coordinator.includes(PROJECT, "c2", "c2"));
    assert!(roll.coordinator.includes(PROJECT, "c3", "c2"));
    assert!(!roll.coordinator.includes(PROJECT, "c2", "c3"));
}

#[gpui::test]
async fn a_stop_first_change_keeps_every_lane_on_the_commit_before_it(cx: &mut TestAppContext) {
    // A stop-first change waits for the rollout: lanes keep taking jobs before it.
    let mut bench = Bench::new(cx);
    bench.start(cx).await;
    bench.land(&[("lanes/lanes.toml", Some("a"), "b")], "", "", cx);
    for lane in LANES {
        bench.end(lane, RunStatus::Succeeded, cx);
        assert_eq!(bench.commit_of(lane), "c1");
    }
    bench.assert_nothing_stopped();
}

/// Lanes that each hold a job: every lane asks for a commit it will not use now.
struct BusyLanes;

impl RollLanes for BusyLanes {
    fn lane_count(&self) -> Result<usize, RollError> {
        Ok(3)
    }

    fn table_commit(&self) -> Option<String> {
        None
    }

    fn has_job(&self, _lane: &str) -> bool {
        true
    }
}

fn lane_row(roll: &Roll, lane: &str) -> LaneCommit {
    let rows = roll.store.scan("roll", &lane_key(lane)).unwrap();
    let json = rows
        .first()
        .and_then(|(_, value)| crate::core::heal_store::json_of(value))
        .unwrap();
    LaneCommit::from_json(json).unwrap()
}

#[test]
fn a_lane_that_holds_its_job_is_answered_but_keeps_its_last_commit() {
    let root = TempDir::new().unwrap();
    let repo = Arc::new(FakeRepo::default());
    repo.land(&[("plan.md", None, "plan")], "", "");
    let store: Arc<dyn HealStore> = Arc::new(StateWriterHealStore(writer(&root)));
    let roll = roll_over(store, repo, Arc::new(BusyLanes), Arc::default());
    roll.coordinator.started().unwrap();
    roll.coordinator.job_started("build-1", "r1", "c1");
    roll.repo
        .land(&[(PROMPT, Some("a"), "b")], LIVE_PROMPTS, "");
    roll.repo.land(&[(PROMPT, Some("b"), "c")], "", safe());
    roll.coordinator.verified_commit_changed().unwrap();

    // The lane asks while it holds its job: the answer is not its job's commit.
    let answer = roll.coordinator.commit_for_job(Some("build-1"), "c3");
    assert!(matches!(answer, JobCommit::Use(_)), "{answer:?}");
    let row = lane_row(&roll, "build-1");
    assert_eq!(
        (row.commit.as_str(), row.run.as_str()),
        ("c1", "r1"),
        "the lane keeps the commit of the job it holds"
    );
    assert_eq!(
        roll.coordinator.canary().unwrap(),
        None,
        "a lane that holds its job is not made the canary"
    );
    // Asking again changes nothing.
    roll.coordinator.commit_for_job(Some("build-1"), "c3");
    assert_eq!(lane_row(&roll, "build-1").commit, "c1");
}

#[gpui::test]
async fn roll_apply_releases_a_held_canary(cx: &mut TestAppContext) {
    let (bench, c2) = marked_prompt_change_reaches_the_canary(cx).await;
    let (canary_run, ..) = bench.job_of("build-1");
    bench.roll.runs.facts.lock().unwrap().insert(
        canary_run,
        RunFacts {
            workflow: "w".into(),
            failure_key: Some("definition:bad prompt".into()),
            failure_class: Some(FailureClass::Definition),
            lane: Some("build-1".into()),
            ..RunFacts::default()
        },
    );
    bench.end("build-1", RunStatus::Failed, cx);
    assert_eq!(
        bench.roll.coordinator.canary().unwrap().unwrap().state,
        CanaryState::Held
    );

    let mut person = WorkContext::at_keyboard(PersonAtKeyboard::for_test());
    let applied = bench
        .roll
        .coordinator
        .apply(Agreement::Keyboard(&mut person))
        .unwrap();
    assert!(applied.released, "{applied:?}");
    assert_eq!(applied.upto.map(|upto| upto.commit), Some(c2.clone()));
    assert_eq!(bench.roll.coordinator.canary().unwrap(), None);

    // The change probes again: the next lane to ask takes it as the canary.
    bench.end("build-3", RunStatus::Succeeded, cx);
    assert_eq!(bench.commit_of("build-3"), c2);
    let canary = bench.roll.coordinator.canary().unwrap().unwrap();
    assert_eq!(
        (canary.lane.as_str(), canary.state),
        ("build-3", CanaryState::Probing)
    );
    // Nothing is held now, so a second apply releases nothing.
    let again = bench
        .roll
        .coordinator
        .apply(Agreement::Keyboard(&mut WorkContext::at_keyboard(
            PersonAtKeyboard::for_test(),
        )))
        .unwrap();
    assert!(!again.released);
    bench.assert_nothing_stopped();
}

#[gpui::test]
fn an_installed_roll_answers_its_projects_lanes_and_the_hub_until_released(
    cx: &mut TestAppContext,
) {
    let root = TempDir::new().unwrap();
    let roll = bare_roll(&root, 1);
    // An undeclared definition change is stop-first: the roll keeps the lane on `c1`.
    roll.repo.land(&[(DEFINITION, Some("a"), "b")], "", "");
    roll.coordinator.verified_commit_changed().unwrap();
    let lane = LaneId::parse("build-1").unwrap();
    let hub = cx.update(HealHubGlobal::get);
    let rolls = cx.update(crate::roll::roll_hub::RollHub::global);
    // The project's lanes are made before its roll is installed.
    let policy = cx.update(|cx| {
        install_roll_seams(&rolls, cx);
        JobDefinitionPolicies::current_for(PROJECT, cx)
    });
    assert_eq!(
        policy.commit_for_job(Some(&lane), "c2"),
        JobCommit::Use("c2".into()),
        "with no roll yet, master"
    );
    assert!(rolls.roll(PROJECT).is_none());

    cx.update(|cx| install_roll(roll.coordinator.clone(), None, cx));
    cx.run_until_parked();
    let installed = rolls
        .roll(PROJECT)
        .expect("the hub answers the installed roll");
    assert!(Arc::ptr_eq(&installed, &roll.coordinator));
    assert_eq!(
        policy.commit_for_job(Some(&lane), "c2"),
        JobCommit::Use("c1".into()),
        "the lanes made before ask the installed roll"
    );

    // The writer moves away: the hub answers no roll and the lanes take master.
    hub.release(PROJECT);
    assert!(rolls.roll(PROJECT).is_none());
    assert_eq!(
        policy.commit_for_job(Some(&lane), "c2"),
        JobCommit::Use("c2".into())
    );
}

/// Lanes that cannot be counted.
struct BrokenLanes;

impl RollLanes for BrokenLanes {
    fn lane_count(&self) -> Result<usize, RollError> {
        Err(RollError::LaneCount(anyhow::anyhow!("state is locked")))
    }

    fn table_commit(&self) -> Option<String> {
        None
    }

    fn has_job(&self, _lane: &str) -> bool {
        false
    }
}

#[test]
fn a_roll_command_while_supervision_is_off_says_so() {
    let root = TempDir::new().unwrap();
    let repo = Arc::new(FakeRepo::default());
    let store: Arc<dyn HealStore> = Arc::new(StateWriterHealStore(writer(&root)));
    let roll = roll_switched(false, store, repo, Arc::new(NoLanes(1)), Arc::default());
    let refused = roll
        .coordinator
        .mark_safe(1, "kim", "why", None)
        .unwrap_err();
    assert!(matches!(refused, RollError::SupervisionOff));
    assert_eq!(refused.to_string(), "supervision is off");
}

#[test]
fn a_change_that_is_not_classified_is_named() {
    let root = TempDir::new().unwrap();
    let roll = bare_roll(&root, 3);
    let refused = roll
        .coordinator
        .mark_safe(99, "kim", "why", None)
        .unwrap_err();
    assert!(matches!(refused, RollError::NotClassified { seq: 99 }));
    assert_eq!(refused.to_string(), "change 99 is not classified");
}

#[test]
fn a_change_that_asks_for_no_stop_is_named() {
    let root = TempDir::new().unwrap();
    let roll = bare_roll(&root, 3);
    let refused = roll
        .coordinator
        .stopping(7, Restart::default())
        .unwrap_err();
    assert!(matches!(refused, RollError::NoStopAsked { seq: 7 }));
    assert_eq!(refused.to_string(), "change 7 asks for no stop");
}

#[test]
fn lanes_that_cannot_be_read_make_a_job_wait_with_the_same_words() {
    let root = TempDir::new().unwrap();
    let repo = Arc::new(FakeRepo::default());
    repo.land(&[("plan.md", None, "plan")], "", "");
    let store: Arc<dyn HealStore> = Arc::new(StateWriterHealStore(writer(&root)));
    let roll = roll_over(store, repo, Arc::new(BrokenLanes), Arc::default());
    roll.coordinator.started().unwrap();
    assert_eq!(
        roll.coordinator.commit_for_job(Some("build-1"), "c1"),
        JobCommit::Wait("the lanes cannot be read: state is locked".to_string())
    );
}

/// A git failure read through `ProjectRepoRoll` reaches the roll as git's own words, unchanged.
#[test]
fn project_repo_roll_reports_a_failed_git_log_as_git_said_it() {
    use bongos_project_repo::{
        CreateRequest, Git, LayoutTemplates, ProjectRepo, RepositoryLocations,
    };

    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let mut locations =
        RepositoryLocations::load(root.join("state").join("project-repositories.toml")).unwrap();
    let repo = bongos_git::run_blocking(ProjectRepo::create_with(
        CreateRequest {
            title: "Roll".to_string(),
            folder: root.join("roll"),
            layout: LayoutTemplates::default(),
            repositories: Vec::new(),
            remote: None,
        },
        &mut locations,
        || Git::locate().map(Git::isolated),
    ))
    .unwrap();
    let roll = crate::roll::roll_coordinator::ProjectRepoRoll(repo);
    let landing = Landing {
        seq: 1,
        commit: "0123456789abcdef0123456789abcdef01234567".to_string(),
        change_id: String::new(),
        subject: String::new(),
    };

    let error = crate::roll::roll_coordinator::RollRepo::details(&roll, &landing)
        .err()
        .expect("a missing commit cannot be read");

    assert_eq!(
        error.to_string(),
        "git log -1 --format=%ct%n%B 0123456789abcdef0123456789abcdef01234567 failed: fatal: bad object 0123456789abcdef0123456789abcdef01234567"
    );
}
