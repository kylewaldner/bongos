//! Lane job pools over feature 48's dispatcher, with a fake host and run engine, and real brokers
//! and stores in temporary directories. The liveness of every process and the clock are the
//! test's; nothing sleeps.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bongos_checks::{CheckPools as _, Holder as CheckHolder, PoolRequest};
use bongos_lanes::{
    BeforeJob, JobEnd, JobEngine, JobHook, JobHookCx, JobHooks, LaneTarget, Lanes, LanesHost,
    LanesParts, LanesStarted, RunEnd, StartLanes, VerifiedCommitPolicy, read_state,
};
use bongos_lanes_model::{
    Author, JobRecord, LaneId, LaneState, LaneTable, LanesState, OpenTodo, PickGraph, PickTask,
    Problem, TaskState, WaitReason, parse_accepting,
};
use bongos_pools_model::{Level, Need, NeedMode, PoolKind, Timestamp};
use bongos_project_repo::StateWriter;
use bongos_workflow::lifecycle::RefusalKind;
use bongos_workflow::{Refusal, RunId, RunStatus, StartRequest, StartSubject, WorkflowEvent};
use bongos_workflow_model::NodeKey;
use futures::FutureExt as _;
use futures::channel::oneshot;
use gpui::{App, Task, TestAppContext};
use settings::Settings as _;
use tempfile::TempDir;

use crate::broker_tests::{Project, START, World, holder, lease, location, pool, timing, watch};
use crate::store_test_support::{host, writer};
use crate::{
    BrokerParts, JobPools, PoolBroker, PoolsEvent, PoolsForChecks, ProjectStore, ReleaseWhy,
    Request, clock_text, pool_wait_text,
};

const DISPATCHER_RUN: &str = "0190dispatcher";
const SINCE: &str = "2026-03-01T10:00:00Z";

/// `count` build lanes whose binding holds `jobs` shared for each job.
fn shared_jobs(count: u32) -> String {
    format!(
        "schema = 1\n[[kind]]\nname = \"build\"\ncount = {count}\n[kind.binding]\npools = [\"jobs\"]\n"
    )
}

/// `count` build lanes with no binding pools.
fn no_pools(count: u32) -> String {
    format!("schema = 1\n[[kind]]\nname = \"build\"\ncount = {count}\n")
}

pub(crate) struct TestHost {
    project: String,
    table: String,
    pub(crate) graph: RefCell<PickGraph>,
    /// The project's repositories by name, with their primary checkout.
    pub(crate) repositories: RefCell<BTreeMap<String, std::path::PathBuf>>,
}

impl LanesHost for TestHost {
    fn project_id(&self) -> String {
        self.project.clone()
    }

    fn is_repository_project(&self) -> bool {
        true
    }

    fn lane_table(&self, _commit: &str) -> Result<LaneTable, String> {
        parse_accepting(&self.table, &crate::LANE_TABLE_KEYS).map_err(|error| error.message)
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
        SINCE.to_string()
    }

    fn reevaluate_interval(&self, _cx: &App) -> Duration {
        Duration::from_secs(3600)
    }

    fn project_repository(&self, name: Option<&str>, _cx: &App) -> Option<std::path::PathBuf> {
        let repositories = self.repositories.borrow();
        match name {
            Some(name) => repositories.get(name).cloned(),
            None if repositories.len() == 1 => repositories.values().next().cloned(),
            None => None,
        }
    }

    fn repository_count(&self, _cx: &App) -> usize {
        self.repositories.borrow().len()
    }
}

type Observer = Box<dyn Fn(&WorkflowEvent, &mut App)>;

/// The run engine of the tests: it records every job start and keeps each run's status, which
/// the test changes.
#[derive(Default)]
pub(crate) struct FakeEngine {
    jobs: RefCell<Vec<StartRequest>>,
    status: RefCell<BTreeMap<String, (String, RunStatus)>>,
    /// The next job start is refused with this.
    pub(crate) refuse: RefCell<Option<Refusal>>,
    /// The `instances` of each workflow; a workflow not listed is unlimited.
    pub(crate) limits: RefCell<BTreeMap<String, u32>>,
    /// The failure each failed run recorded.
    failures: RefCell<BTreeMap<String, String>>,
    /// What each failed run tells of its attempt ([`FakeEngine::set_facts`]).
    facts: RefCell<BTreeMap<String, bongos_pools_model::AttemptFacts>>,
    observers: RefCell<Vec<Rc<Observer>>>,
    /// While set, every cancel is refused.
    pub(crate) refuse_cancel: std::cell::Cell<bool>,
    /// How many cancels were asked for, refused ones too.
    pub(crate) cancels: std::cell::Cell<usize>,
}

impl JobEngine for FakeEngine {
    fn start(&self, request: StartRequest, _cx: &mut App) -> Result<RunId, Refusal> {
        if matches!(request.subject, StartSubject::Project { .. }) && request.run_id.is_none() {
            return Ok(DISPATCHER_RUN.to_string());
        }
        self.jobs.borrow_mut().push(request.clone());
        if let Some(refusal) = self.refuse.borrow_mut().take() {
            return Err(refusal);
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

    fn instance_limit(&self, workflow: &str) -> Option<u32> {
        self.limits.borrow().get(workflow).copied()
    }

    fn run_failure(&self, run: &str) -> Option<String> {
        self.failures.borrow().get(run).cloned()
    }

    fn run_attempt_facts(&self, run: &str) -> Option<bongos_pools_model::AttemptFacts> {
        self.facts.borrow().get(run).cloned()
    }

    fn observe(&self, f: Observer, _cx: &mut App) {
        self.observers.borrow_mut().push(Rc::new(f));
    }

    fn end_dispatcher(&self, _run: &str, _end: RunEnd, _note: &str, _cx: &mut App) {}

    fn cancel_run(&self, run: &str, cx: &mut App) -> Result<(), String> {
        self.cancels.set(self.cancels.get() + 1);
        if self.refuse_cancel.get() {
            return Err(format!("run {run} cannot be cancelled now"));
        }
        self.set(run, RunStatus::Cancelled, cx);
        Ok(())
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

    /// The run fails with `failure`, as its `Ended.failure` records it.
    pub(crate) fn fail(&self, run: &str, failure: &str, cx: &mut App) {
        self.failures
            .borrow_mut()
            .insert(run.to_string(), failure.to_string());
        self.set(run, RunStatus::Failed, cx);
    }

    /// A run recorded with `status` (and `failure`, when it failed) while nothing watched: no
    /// observer hears of it.
    pub(crate) fn record(&self, run: &str, status: RunStatus, failure: Option<&str>) {
        self.status
            .borrow_mut()
            .insert(run.to_string(), ("fix".to_string(), status));
        if let Some(failure) = failure {
            self.failures
                .borrow_mut()
                .insert(run.to_string(), failure.to_string());
        }
    }

    /// Run `run`'s attempt facts are `facts` from now on.
    pub(crate) fn set_facts(&self, run: &str, facts: bongos_pools_model::AttemptFacts) {
        self.facts.borrow_mut().insert(run.to_string(), facts);
    }

    /// Every job start asked for, in order.
    pub(crate) fn requests(&self) -> Vec<StartRequest> {
        self.jobs.borrow().clone()
    }

    pub(crate) fn job_tasks(&self) -> Vec<String> {
        self.jobs
            .borrow()
            .iter()
            .map(|request| request.task_id().unwrap_or_default().to_string())
            .collect()
    }
}

fn leaf(id: &str) -> PickTask {
    let mut task = PickTask::leaf(id);
    task.open_todo = Some(OpenTodo {
        index: 0,
        name: "implement".to_string(),
        workflow: Some("w".to_string()),
    });
    task
}

pub(crate) fn graph(ids: &[&str]) -> PickGraph {
    let tasks: Vec<PickTask> = ids.iter().map(|id| leaf(id)).collect();
    let top = tasks.iter().map(|task| task.id.clone()).collect();
    PickGraph::new(top, tasks)
}

pub(crate) use crate::test_support::definitions;

/// One project's lanes over a fake host and engine.
pub(crate) struct LaneBench {
    _root: TempDir,
    pub(crate) writer: Arc<StateWriter>,
    pub(crate) host: Rc<TestHost>,
    pub(crate) engine: Rc<FakeEngine>,
    pub(crate) lanes: Lanes,
}

impl LaneBench {
    pub(crate) fn new(project: &str, table: &str, tasks: &[&str]) -> LaneBench {
        let root = TempDir::new().unwrap();
        let writer = writer(&location(root.path(), project));
        writer
            .transact(|tx| tx.set_verified_commit("c1", Arc::new(definitions())))
            .unwrap();
        let host = Rc::new(TestHost {
            project: project.to_string(),
            table: table.to_string(),
            graph: RefCell::new(graph(tasks)),
            repositories: RefCell::default(),
        });
        let engine = Rc::new(FakeEngine::default());
        let lanes = Lanes::new(LanesParts {
            host: host.clone(),
            engine: engine.clone(),
            policy: Rc::new(VerifiedCommitPolicy),
            writer: writer.clone(),
        });
        LaneBench {
            _root: root,
            writer,
            host,
            engine,
            lanes,
        }
    }

    pub(crate) async fn start(&self, cx: &mut TestAppContext) -> LanesStarted {
        let request = StartLanes {
            bound: None,
            max_jobs: None,
            unattended: None,
            only_kind: None,
            by: Author::Person("kim".to_string()),
        };
        let task = cx.update(|cx| self.lanes.start(request, cx));
        let started = task.await.unwrap();
        cx.run_until_parked();
        started
    }

    /// The directory every part of the project is in.
    pub(crate) fn root(&self) -> &std::path::Path {
        self._root.path()
    }

    pub(crate) fn state(&self) -> LanesState {
        self.writer.read(read_state).unwrap()
    }

    pub(crate) fn lane(&self, index: u32) -> bongos_lanes_model::LaneRecord {
        self.state().lanes[&LaneId::new("build", index)].clone()
    }

    pub(crate) fn run_of(&self, task: &str) -> String {
        self.state()
            .lanes
            .values()
            .filter_map(|lane| lane.job.as_ref())
            .find(|job| {
                job.subject
                    == bongos_lanes_model::RunSubject::Task(bongos_lanes_model::TaskId::new(task))
            })
            .map(|job| job.run_id.clone())
            .unwrap_or_else(|| panic!("no lane works on {task}"))
    }

    fn lane_of(&self, task: &str) -> u32 {
        self.state()
            .lanes
            .iter()
            .find(|(_, lane)| {
                lane.job.as_ref().is_some_and(|job| {
                    job.subject
                        == bongos_lanes_model::RunSubject::Task(bongos_lanes_model::TaskId::new(
                            task,
                        ))
                })
            })
            .map(|(id, _)| id.index)
            .unwrap_or_else(|| panic!("no lane works on {task}"))
    }

    /// The task is done and its job's run succeeded.
    pub(crate) fn finish(&self, task: &str, cx: &mut TestAppContext) {
        let run = self.run_of(task);
        {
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
        cx.update(|cx| self.engine.set(&run, RunStatus::Succeeded, cx));
        cx.run_until_parked();
    }

    fn wait_text(&self, index: u32) -> Option<String> {
        self.lane(index).reason.as_ref().and_then(pool_wait_text)
    }
}

/// A broker of project `id` whose `jobs` is a reader/writer pool, served as the lane job pools.
fn pools_of(world: &World, cx: &mut TestAppContext, ids: &[&str]) -> (Vec<Project>, JobPools) {
    let brokers = PoolsForChecks::new();
    let projects: Vec<Project> = ids
        .iter()
        .map(|id| {
            let project =
                world.project(cx, id, host(1), vec![pool("jobs", PoolKind::Rw, 1)], vec![]);
            brokers.insert(project.broker.clone());
            project
        })
        .collect();
    let tables: Rc<RefCell<BTreeMap<String, String>>> = Rc::default();
    let jobs = JobPools::new(
        brokers,
        Rc::new(move |project, _commit, _cx| {
            Task::ready(Ok(tables.borrow().get(project).cloned()))
        }),
        cx.foreground_executor().clone(),
    );
    cx.update(|cx| jobs.install(cx));
    (projects, jobs)
}

/// A job pools whose lane table reader answers `table` for every project.
fn pools_with_table(
    world: &World,
    cx: &mut TestAppContext,
    table: &str,
) -> (Project, JobPools, Rc<RefCell<Vec<Option<String>>>>) {
    let brokers = PoolsForChecks::new();
    let project = world.project(
        cx,
        "p",
        host(1),
        vec![pool("jobs", PoolKind::Rw, 1)],
        vec![],
    );
    brokers.insert(project.broker.clone());
    let asked: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
    let seen = asked.clone();
    let table = table.to_string();
    let jobs = JobPools::new(
        brokers,
        Rc::new(move |_project, commit, _cx| {
            seen.borrow_mut().push(commit.map(str::to_string));
            Task::ready(Ok(Some(table.clone())))
        }),
        cx.foreground_executor().clone(),
    );
    cx.update(|cx| jobs.install(cx));
    (project, jobs, asked)
}

fn exclusive(pool: &str) -> Need {
    Need {
        pool: pool.to_string(),
        mode: Some(NeedMode::Exclusive),
        count: None,
    }
}

/// The release check run's first step asking for `jobs` exclusive.
fn release_check() -> Request {
    let mut holder = holder(
        "release-run",
        Level::Step {
            key: "full-suite".to_string(),
        },
    );
    holder.label = bongos_pools_model::HolderLabel("release check".to_string());
    Request {
        needs: vec![exclusive("jobs")],
        holder,
    }
}

/// The owners holding `jobs` now and those waiting for it, in order.
fn jobs_rows(project: &Project) -> (Vec<String>, Vec<String>) {
    let (table, _) = project.broker.tables();
    let pool = &table.pools["jobs"];
    (
        pool.holds
            .iter()
            .map(|hold| hold.holder.path.owner.0.clone())
            .collect(),
        pool.waiters
            .iter()
            .map(|waiter| waiter.holder.path.owner.0.clone())
            .collect(),
    )
}

fn turnstile_text() -> String {
    format!(
        "waiting for `jobs` (release check holds it exclusive, queued {})",
        clock_text(Timestamp(START))
    )
}

// Scenario: three lanes hold `jobs` shared; the release check's exclusive
// request waits; each lane finishes its job and then waits behind it (the turnstile); the release
// check runs once the last lane finished, and the lanes resume when it ends.
#[gpui::test]
async fn a_queued_writer_stops_new_lane_jobs_until_it_ran(cx: &mut TestAppContext) {
    let world = World::new();
    let (project, jobs, asked) = pools_with_table(&world, cx, &shared_jobs(3));
    let bench = LaneBench::new("p", &shared_jobs(3), &["a", "b", "c", "d", "e", "f"]);
    let _started = bench.start(cx).await;

    assert_eq!(bench.engine.job_tasks(), ["a", "b", "c"]);
    // Every job read the lane table at its definition commit.
    assert_eq!(asked.borrow().len(), 3);
    assert!(
        asked
            .borrow()
            .iter()
            .all(|commit| commit.as_deref() == Some("c1"))
    );
    let runs: Vec<String> = ["a", "b", "c"]
        .iter()
        .map(|task| bench.run_of(task))
        .collect();
    assert_eq!(jobs_rows(&project).0, runs);
    for run in &runs {
        assert_eq!(jobs.job_pools(run), ["jobs"]);
    }

    let check = watch(cx, project.broker.acquire(release_check()));
    cx.run_until_parked();
    assert!(check.borrow().is_none());
    assert_eq!(jobs_rows(&project).1, ["release-run"]);

    // Each lane finishes its job and then waits behind the writer.
    for task in ["a", "b"] {
        let index = bench.lane_of(task);
        bench.finish(task, cx);
        assert!(
            check.borrow().is_none(),
            "the writer waits for the last reader"
        );
        let lane = bench.lane(index);
        assert_eq!(lane.state, LaneState::Waiting);
        assert_eq!(bench.wait_text(index), Some(turnstile_text()));
        assert_eq!(bench.engine.job_tasks(), ["a", "b", "c"]);
    }

    // The last lane finishes: the release check runs; every lane waits while it holds `jobs`.
    let last = bench.lane_of("c");
    bench.finish("c", cx);
    let check_lease = lease(&check);
    assert_eq!(jobs_rows(&project).0, ["release-run"]);
    assert_eq!(bench.engine.job_tasks(), ["a", "b", "c"]);
    for index in 1..=3 {
        assert_eq!(bench.lane(index).state, LaneState::Waiting);
        let text = bench.wait_text(index).unwrap();
        assert!(
            text.starts_with("waiting for `jobs` (release check holds it exclusive, since "),
            "lane {index}: {text}"
        );
    }
    assert_eq!(bench.lane(last).state, LaneState::Waiting);

    // It ends: the lanes resume.
    drop(check_lease);
    cx.run_until_parked();
    let mut started = bench.engine.job_tasks();
    started.sort();
    assert_eq!(started, ["a", "b", "c", "d", "e", "f"]);
    for index in 1..=3 {
        assert_eq!(bench.lane(index).state, LaneState::Running);
        assert_eq!(bench.lane(index).reason, None);
    }
    assert!(jobs.waiting_jobs().is_empty());
    assert_eq!(jobs.held_jobs().len(), 3);
}

/// A second broker of project `p`'s store in another process (`host(2)`), with `jobs` declared.
fn other_host_broker(world: &World, cx: &mut TestAppContext, project: &Project) -> PoolBroker {
    let (store, _) = ProjectStore::open(
        project.project_store.writer().clone(),
        world.context(host(2)),
    )
    .unwrap();
    let broker = PoolBroker::new(BrokerParts {
        project: project.broker.project().clone(),
        project_store: Arc::new(store),
        machine: None,
        readers: project.readers.clone(),
        definitions: None,
        disk_root: std::env::temp_dir(),
        timing: timing(),
        foreground: cx.foreground_executor().clone(),
        background: cx.executor(),
        keep: None,
    });
    let declared = broker.declare(vec![pool("jobs", PoolKind::Rw, 1)], vec![]);
    cx.run_until_parked();
    cx.foreground_executor().block_on(declared).unwrap();
    broker
}

// The exclusive holder runs in another process; when that process dies, its hold goes with it
// and the lanes take their jobs.
#[gpui::test]
async fn killing_the_exclusive_holders_host_lets_the_lanes_in(cx: &mut TestAppContext) {
    let world = World::new();
    let (project, jobs, _) = pools_with_table(&world, cx, &shared_jobs(2));
    let other = other_host_broker(&world, cx, &project);
    let check = watch(cx, other.acquire(release_check()));
    cx.run_until_parked();
    let check_lease = lease(&check);

    let bench = LaneBench::new("p", &shared_jobs(2), &["a", "b"]);
    let _started = bench.start(cx).await;
    assert!(bench.engine.job_tasks().is_empty());
    for index in 1..=2 {
        assert_eq!(bench.lane(index).state, LaneState::Waiting);
        let text = bench.wait_text(index).unwrap();
        assert!(
            text.starts_with("waiting for `jobs` (release check holds it exclusive, since "),
            "{text}"
        );
    }
    assert_eq!(jobs.waiting_jobs().len(), 2);

    world.live.kill(2);
    world.advance(cx, Duration::from_millis(1000));

    let mut started = bench.engine.job_tasks();
    started.sort();
    assert_eq!(started, ["a", "b"]);
    assert_eq!(jobs_rows(&project).0.len(), 2);
    assert!(
        project.events.borrow().iter().any(|event| matches!(
            event,
            PoolsEvent::Released { owner, why: ReleaseWhy::Dead, .. } if owner.0 == "release-run"
        )),
        "{:?}",
        project.events.borrow()
    );
    // Its late drop releases nothing twice.
    drop(check_lease);
    drop(other);
    cx.run_until_parked();
    assert_eq!(jobs_rows(&project).0.len(), 2);
}

fn check_request(run: Option<(String, NodeKey)>) -> PoolRequest {
    PoolRequest {
        project_id: "p".to_string(),
        needs: vec![toml::Value::String("jobs".to_string())],
        holder: CheckHolder {
            task_id: "a".to_string(),
            check: "build".to_string(),
            part: 1,
            run,
            host_pid: 1,
        },
    }
}

// A check of a lane job asking for `jobs` shared is satisfied by the job's own hold, even
// while a writer waits; a check outside any job queues behind the writer.
#[gpui::test]
async fn a_lane_jobs_check_does_not_queue_behind_the_writer(cx: &mut TestAppContext) {
    let world = World::new();
    let brokers = PoolsForChecks::new();
    let project = world.project(
        cx,
        "p",
        host(1),
        vec![pool("jobs", PoolKind::Rw, 1)],
        vec![],
    );
    brokers.insert(project.broker.clone());
    let table = shared_jobs(1);
    let jobs = JobPools::new(
        brokers.clone(),
        Rc::new(move |_, _, _| Task::ready(Ok(Some(table.clone())))),
        cx.foreground_executor().clone(),
    );
    cx.update(|cx| jobs.install(cx));
    let bench = LaneBench::new("p", &shared_jobs(1), &["a"]);
    let _started = bench.start(cx).await;
    let run = bench.run_of("a");
    let writer = watch(cx, project.broker.acquire(release_check()));
    cx.run_until_parked();
    assert!(writer.borrow().is_none());

    let mut own = brokers.acquire(check_request(Some((
        run.clone(),
        NodeKey::new("checks", 1),
    ))));
    let mut stranger = brokers.acquire(check_request(None));
    cx.run_until_parked();

    let own_lease = own.ready().now_or_never();
    assert!(matches!(own_lease, Some(Ok(_))), "{own_lease:?}");
    assert!(stranger.ready().now_or_never().is_none());
    assert_eq!(jobs_rows(&project).0, [run]);
}

// The release check's step run inside a lane job holding `jobs` shared would wait on its own job:
// it is refused with the own-hold text.
#[gpui::test]
async fn the_release_check_inside_a_lane_job_is_refused_by_its_own_hold(cx: &mut TestAppContext) {
    let world = World::new();
    let (project, _jobs, _) = pools_with_table(&world, cx, &shared_jobs(1));
    let bench = LaneBench::new("p", &shared_jobs(1), &["a"]);
    let _started = bench.start(cx).await;
    let run = bench.run_of("a");

    let mut request = release_check();
    request.holder.path.owner = bongos_pools_model::OwnerKey(run.clone());
    let answer = watch(cx, project.broker.acquire(request));
    cx.run_until_parked();

    let refused = match answer.borrow_mut().take() {
        Some(Err(refused)) => refused,
        other => panic!("expected a refusal, got {other:?}"),
    };
    assert_eq!(
        refused.to_string(),
        "lane build-1, job on a holds `jobs` shared; it cannot also wait for it exclusive"
    );
    assert_eq!(jobs_rows(&project), (vec![run], vec![]));
}

/// A job hook after the pools' that holds `before_job` until the test answers, and records every
/// end it is told.
#[derive(Default)]
struct GateHook {
    gated: AtomicBool,
    gates: Mutex<Vec<oneshot::Sender<BeforeJob>>>,
    ends: Mutex<Vec<(String, JobEnd)>>,
}

impl GateHook {
    fn open(&self, decision: BeforeJob) {
        for gate in self.gates.lock().unwrap().drain(..) {
            gate.send(decision.clone()).ok();
        }
    }

    fn ends(&self) -> Vec<(String, JobEnd)> {
        self.ends.lock().unwrap().clone()
    }
}

impl JobHook for GateHook {
    fn before_job(
        &self,
        _lane: &LaneId,
        _job: &JobRecord,
        _hcx: JobHookCx,
        cx: &mut App,
    ) -> Task<BeforeJob> {
        if !self.gated.load(Ordering::SeqCst) {
            return Task::ready(BeforeJob::Go);
        }
        let (sender, receiver) = oneshot::channel();
        self.gates.lock().unwrap().push(sender);
        cx.foreground_executor()
            .spawn(async move { receiver.await.unwrap_or(BeforeJob::Go) })
    }

    fn after_job(&self, _lane: &LaneId, job: &JobRecord, end: &JobEnd, _cx: &mut App) -> Task<()> {
        self.ends
            .lock()
            .unwrap()
            .push((job.run_id.clone(), end.clone()));
        Task::ready(())
    }
}

fn gate_after_pools(cx: &mut TestAppContext) -> Arc<GateHook> {
    let gate = Arc::new(GateHook::default());
    gate.gated.store(true, Ordering::SeqCst);
    let hook = gate.clone();
    cx.update(|cx| JobHooks::register(hook, cx));
    gate
}

/// The run of the lane's job, which has not started.
fn reserved_run(bench: &LaneBench) -> String {
    bench.lane(1).job.expect("the lane holds a job").run_id
}

// Feature 20 refuses the start after every hook said `Go`: `after_job` hears `Refused`, the job's
// hold goes and the waiter behind it is granted.
#[gpui::test]
async fn a_refused_start_releases_the_job_hold(cx: &mut TestAppContext) {
    let world = World::new();
    let (project, jobs, _) = pools_with_table(&world, cx, &shared_jobs(1));
    let gate = gate_after_pools(cx);
    let bench = LaneBench::new("p", &shared_jobs(1), &["a"]);
    *bench.engine.refuse.borrow_mut() = Some(Refusal::new(
        RefusalKind::LowDiskSpace,
        "Only 1 GB is free.",
        "Free some space.",
    ));
    let _started = bench.start(cx).await;
    let run = reserved_run(&bench);
    assert_eq!(jobs_rows(&project).0, std::slice::from_ref(&run));
    let writer = watch(cx, project.broker.acquire(release_check()));
    cx.run_until_parked();
    assert!(writer.borrow().is_none());

    gate.open(BeforeJob::Go);
    cx.run_until_parked();

    assert_eq!(bench.engine.job_tasks(), ["a"]);
    assert_eq!(
        gate.ends(),
        [(
            run,
            JobEnd::Refused {
                reason: "Only 1 GB is free. Free some space.".to_string()
            }
        )]
    );
    assert!(jobs.held_jobs().is_empty());
    let _writer = lease(&writer);
    assert_eq!(jobs_rows(&project).0, ["release-run"]);
}

// A lane stopped after the pools said `Go` and before its run started: `after_job` hears
// `StoppedBeforeStart` and the job's hold goes.
#[gpui::test]
async fn a_stop_before_the_run_started_releases_the_job_hold(cx: &mut TestAppContext) {
    let world = World::new();
    let (project, jobs, _) = pools_with_table(&world, cx, &shared_jobs(1));
    let gate = gate_after_pools(cx);
    let bench = LaneBench::new("p", &shared_jobs(1), &["a"]);
    let _started = bench.start(cx).await;
    let run = reserved_run(&bench);
    let writer = watch(cx, project.broker.acquire(release_check()));
    cx.run_until_parked();
    assert!(writer.borrow().is_none());

    cx.update(|cx| {
        bench
            .lanes
            .stop(LaneTarget::All, Author::Person("kim".to_string()), cx)
            .unwrap()
    });
    cx.run_until_parked();

    assert!(bench.engine.job_tasks().is_empty());
    assert_eq!(gate.ends(), [(run, JobEnd::StoppedBeforeStart)]);
    assert_eq!(bench.lane(1).state, LaneState::Stopped);
    assert!(jobs.held_jobs().is_empty());
    let _writer = lease(&writer);
    assert_eq!(jobs_rows(&project).0, ["release-run"]);
}

// The wait graph names a waiting job's request by the host and id the broker queued it under.
#[gpui::test]
async fn a_waiting_job_reports_its_pending_request(cx: &mut TestAppContext) {
    let world = World::new();
    let (project, jobs, _) = pools_with_table(&world, cx, &shared_jobs(1));
    let writer = watch(cx, project.broker.acquire(release_check()));
    cx.run_until_parked();
    let _writer_lease = lease(&writer);
    let bench = LaneBench::new("p", &shared_jobs(1), &["a"]);
    let _started = bench.start(cx).await;
    let run = reserved_run(&bench);

    let pending = jobs.pending_requests(&run);

    let (table, _) = project.broker.tables();
    let queued: Vec<_> = table
        .pools
        .values()
        .flat_map(|pool| &pool.waiters)
        .filter(|waiter| waiter.holder.path.owner.0 == run)
        .map(|waiter| (waiter.holder.host, waiter.request))
        .collect();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending, queued[..1]);
    assert_eq!(pending[0].0, project.broker.host());
    assert!(jobs.pending_requests("no-such-run").is_empty());
}

// A lane stopped while its job still waits for its pools: the wait is dropped, nothing is held,
// and the next request is granted as if it never asked.
#[gpui::test]
async fn a_stop_while_waiting_for_the_pools_leaves_no_row(cx: &mut TestAppContext) {
    let world = World::new();
    let (project, jobs, _) = pools_with_table(&world, cx, &shared_jobs(1));
    let writer = watch(cx, project.broker.acquire(release_check()));
    cx.run_until_parked();
    let writer_lease = lease(&writer);
    let bench = LaneBench::new("p", &shared_jobs(1), &["a"]);
    let _started = bench.start(cx).await;
    assert_eq!(jobs.waiting_jobs().len(), 1);
    assert_eq!(jobs_rows(&project).1.len(), 1);

    cx.update(|cx| {
        bench
            .lanes
            .stop(LaneTarget::All, Author::Person("kim".to_string()), cx)
            .unwrap()
    });
    cx.run_until_parked();

    assert_eq!(bench.lane(1).state, LaneState::Stopped);
    assert!(jobs.waiting_jobs().is_empty());
    assert!(jobs.held_jobs().is_empty());
    assert_eq!(
        jobs_rows(&project),
        (vec!["release-run".to_string()], vec![])
    );
    drop(writer_lease);
    cx.run_until_parked();
    assert_eq!(jobs_rows(&project), (vec![], vec![]));
    assert!(bench.engine.job_tasks().is_empty());
}

// The step after the grant refuses the job: the lease is dropped once, before the refusal, and
// the hooks after the pools' are not asked.
#[gpui::test]
async fn a_refusal_after_the_grant_releases_the_hold_once(cx: &mut TestAppContext) {
    let world = World::new();
    let (project, jobs, _) = pools_with_table(&world, cx, &shared_jobs(1));
    jobs.set_after_grant(Rc::new(|_, _, _, _| {
        Task::ready(Err(WaitReason::Hook {
            point: "before_job".to_string(),
            message: "preflight failed".to_string(),
        }))
    }));
    let gate = gate_after_pools(cx);
    let bench = LaneBench::new("p", &shared_jobs(1), &["a"]);
    let _started = bench.start(cx).await;

    let lane = bench.lane(1);
    assert_eq!(lane.state, LaneState::Waiting);
    assert_eq!(lane.job, None);
    assert_eq!(
        lane.reason,
        Some(WaitReason::Hook {
            point: "before_job".to_string(),
            message: "preflight failed".to_string(),
        })
    );
    assert!(bench.engine.job_tasks().is_empty());
    assert!(gate.ends().is_empty());
    assert!(
        gate.gates.lock().unwrap().is_empty(),
        "the later hook is not asked"
    );
    assert!(jobs.held_jobs().is_empty());
    assert_eq!(jobs_rows(&project), (vec![], vec![]));
    let released = project
        .events
        .borrow()
        .iter()
        .filter(|event| {
            matches!(
                event,
                PoolsEvent::Released {
                    why: ReleaseWhy::Released,
                    ..
                }
            )
        })
        .count();
    assert_eq!(released, 1);
    let writer = watch(cx, project.broker.acquire(release_check()));
    cx.run_until_parked();
    let _writer = lease(&writer);
}

// A lane picks a task and waits for `jobs`; an item is pushed to a queue it pulls before the
// picker meanwhile. Once `jobs` is granted the task's job is dropped unstarted and the lane picks
// again, taking the item first.
#[gpui::test]
async fn an_item_pushed_while_a_job_waits_for_its_pools_is_taken_first(cx: &mut TestAppContext) {
    use crate::queues_tests::{FIXES, book, claimed, clock, item_jobs, put_item};
    let table = "schema = 1\n[[kind]]\nname = \"build\"\ncount = 1\npulls = [{ queue = \"fixes\", priority = \"before_picker\", workflow = \"fix\", inputs = { failing = \"item.test\" } }]\n[kind.binding]\npools = [\"jobs\"]\n";
    let world = World::new();
    let (project, jobs, _) = pools_with_table(&world, cx, table);
    let queues = book("p", FIXES);
    jobs.set_arrived_first(crate::queues::arrivals(queues.clone()));
    let pulls = Arc::new(crate::QueuePulls::new(queues, clock()));
    cx.update(|cx| bongos_lanes::PickExtensions::register(pulls, cx));
    let check = watch(cx, project.broker.acquire(release_check()));
    cx.run_until_parked();
    let check_lease = lease(&check);

    let bench = LaneBench::new("p", table, &["a"]);
    let _started = bench.start(cx).await;
    let waiting = bench.lane(1).job.expect("the lane picked the task");
    assert_eq!(waiting.extension, None);
    assert!(bench.engine.requests().is_empty());

    put_item(&bench.writer, 1, &[("test", "x")]);
    drop(check_lease);
    cx.run_until_parked();

    let job = bench.lane(1).job.expect("the lane picked again");
    assert_ne!(job.run_id, waiting.run_id);
    assert_eq!(job.workflow, "fix");
    assert_eq!(item_jobs(&bench).len(), 1);
    assert_eq!(
        bench.engine.requests().len(),
        1,
        "the task's job never started"
    );
    assert_eq!(claimed(&bench.writer).len(), 1);
    assert_eq!(jobs.held_jobs().len(), 1);
}

// A binding with no `pools`, and a project with no lane table, ask for nothing.
#[gpui::test]
async fn a_binding_with_no_pools_starts_as_without_pools(cx: &mut TestAppContext) {
    let world = World::new();
    let (project, jobs, _) = pools_with_table(&world, cx, &no_pools(1));
    let writer = watch(cx, project.broker.acquire(release_check()));
    cx.run_until_parked();
    let _writer = lease(&writer);
    let bench = LaneBench::new("p", &no_pools(1), &["a"]);
    let _started = bench.start(cx).await;
    assert_eq!(bench.engine.job_tasks(), ["a"]);
    assert_eq!(bench.lane(1).state, LaneState::Running);
    assert!(jobs.held_jobs().is_empty());
    assert!(jobs.waiting_jobs().is_empty());
    assert_eq!(jobs_rows(&project).0, ["release-run"]);
}

// A fresh home, with pools on by default and nothing declared: the lane runs its job at once with
// no pool, queue, trigger or hook, and nothing waits.
#[gpui::test]
async fn with_nothing_declared_a_lane_runs_with_nothing_to_wait_on(cx: &mut TestAppContext) {
    let world = World::new();
    let project = world.project(cx, "p", host(1), vec![], vec![]);
    let brokers = PoolsForChecks::new();
    brokers.insert(project.broker.clone());
    let table = no_pools(1);
    let jobs = JobPools::new(
        brokers,
        Rc::new(move |_project, _commit, _cx| Task::ready(Ok(Some(table.clone())))),
        cx.foreground_executor().clone(),
    );
    cx.update(|cx| {
        jobs.install(cx);
        let store = settings::SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        crate::PoolsSettings::register(cx);
        assert!(
            crate::PoolsSettings::get_global(cx).enabled,
            "pools are on by default"
        );
        assert!(
            crate::queue_book(cx).is_none(),
            "no queue is kept until one is declared"
        );
        assert!(
            crate::trigger_book(cx).is_none(),
            "no trigger is kept until one is declared"
        );
        assert!(crate::hooks(cx).is_none());
    });
    let bench = LaneBench::new("p", &no_pools(1), &["a"]);
    let _started = bench.start(cx).await;
    assert_eq!(bench.engine.job_tasks(), ["a"]);
    assert_eq!(bench.lane(1).state, LaneState::Running);
    assert!(bench.lane(1).reason.is_none());
    assert!(jobs.held_jobs().is_empty());
    assert!(jobs.waiting_jobs().is_empty());
    assert!(project.broker.tables().0.pools.is_empty());
    assert!(project.broker.tables().1.pools.is_empty());
}

#[gpui::test]
async fn a_project_with_no_lane_table_asks_for_nothing(cx: &mut TestAppContext) {
    let world = World::new();
    // The reader of `pools_of` knows no lane table of any project.
    let (_projects, jobs) = pools_of(&world, cx, &["p"]);
    let bench = LaneBench::new("p", &shared_jobs(1), &["a"]);
    let _started = bench.start(cx).await;
    assert_eq!(bench.engine.job_tasks(), ["a"]);
    assert!(jobs.held_jobs().is_empty());
}

// `after_job` twice, or for a job that never held anything, does nothing.
#[gpui::test]
async fn after_job_twice_or_for_nothing_is_harmless(cx: &mut TestAppContext) {
    let world = World::new();
    let (project, jobs, _) = pools_with_table(&world, cx, &shared_jobs(1));
    let bench = LaneBench::new("p", &shared_jobs(1), &["a"]);
    let _started = bench.start(cx).await;
    let run = bench.run_of("a");
    let job = bench.lane(1).job.unwrap();
    let lane = LaneId::new("build", 1);
    jobs.after_job(&lane, &job, &JobEnd::StoppedBeforeStart);
    jobs.after_job(&lane, &job, &JobEnd::StoppedBeforeStart);
    let mut stranger = job;
    stranger.run_id = "never-asked".to_string();
    jobs.after_job(&lane, &stranger, &JobEnd::StoppedBeforeStart);
    cx.run_until_parked();
    assert_eq!(jobs_rows(&project), (vec![], vec![]));
    let released = project
        .events
        .borrow()
        .iter()
        .filter(|event| matches!(event, PoolsEvent::Released { owner, .. } if owner.0 == run))
        .count();
    assert_eq!(released, 1);

    // The run's real end later finds nothing to release.
    bench.finish("a", cx);
    assert_eq!(jobs_rows(&project), (vec![], vec![]));
}

// Two projects in one process: each lane asks its own project's broker, so a writer of one
// project never holds up the other's lanes.
#[gpui::test]
async fn each_projects_lanes_ask_their_own_broker(cx: &mut TestAppContext) {
    let world = World::new();
    let brokers = PoolsForChecks::new();
    let p = world.project(
        cx,
        "p",
        host(1),
        vec![pool("jobs", PoolKind::Rw, 1)],
        vec![],
    );
    let q = world.project(
        cx,
        "q",
        host(1),
        vec![pool("jobs", PoolKind::Rw, 1)],
        vec![],
    );
    brokers.insert(p.broker.clone());
    brokers.insert(q.broker.clone());
    let table = shared_jobs(1);
    let jobs = JobPools::new(
        brokers,
        Rc::new(move |_, _, _| Task::ready(Ok(Some(table.clone())))),
        cx.foreground_executor().clone(),
    );
    cx.update(|cx| jobs.install(cx));
    let writer = watch(cx, q.broker.acquire(release_check()));
    cx.run_until_parked();
    let _writer = lease(&writer);

    let in_p = LaneBench::new("p", &shared_jobs(1), &["a"]);
    let in_q = LaneBench::new("q", &shared_jobs(1), &["b"]);
    let _p_started = in_p.start(cx).await;
    let _q_started = in_q.start(cx).await;

    assert_eq!(in_p.engine.job_tasks(), ["a"]);
    assert!(in_q.engine.job_tasks().is_empty());
    assert_eq!(in_q.lane(1).state, LaneState::Waiting);
    assert_eq!(jobs_rows(&p).0, [in_p.run_of("a")]);
    assert_eq!(jobs_rows(&q).0, ["release-run"]);
    assert_eq!(jobs_rows(&q).1.len(), 1);
}

#[test]
fn the_wait_text_names_the_pool_and_what_holds_it() {
    assert_eq!(
        pool_wait_text(&WaitReason::Pool {
            name: "jobs".to_string(),
            detail: "release check holds it exclusive, queued 03:00".to_string(),
        }),
        Some("waiting for `jobs` (release check holds it exclusive, queued 03:00)".to_string())
    );
    assert_eq!(
        pool_wait_text(&WaitReason::Pool {
            name: "jobs".to_string(),
            detail: String::new(),
        }),
        Some("waiting for `jobs`".to_string())
    );
    assert_eq!(pool_wait_text(&WaitReason::NoWorkflow), None);
}

#[test]
fn binding_needs_reads_the_kinds_pools_and_names_a_bad_entry() {
    let table = "schema = 1\n[[kind]]\nname = \"build\"\n[kind.binding]\npools = [\"jobs\", { pool = \"gpu\", count = 2 }]\n[kind.binding.hooks]\nafter_job = { run = \"lanes/hooks/prune\" }\n\n[[kind]]\nname = \"docs\"\npulls = [{ queue = \"fixes\", priority = \"before_picker\", workflow = \"fix\" }]\n";
    let needs = crate::binding_needs(table, "build").unwrap();
    assert_eq!(
        needs
            .iter()
            .map(|need| need.pool.as_str())
            .collect::<Vec<_>>(),
        ["jobs", "gpu"]
    );
    assert_eq!(needs[1].count, Some(2));
    assert!(crate::binding_needs(table, "docs").unwrap().is_empty());
    assert!(crate::binding_needs(table, "other").unwrap().is_empty());
    let bad = "schema = 1\n[[kind]]\nname = \"build\"\n[kind.binding]\npools = [3]\n";
    let error = crate::binding_needs(bad, "build").unwrap_err();
    assert!(error.starts_with("lanes/lanes.toml line 5: "), "{error}");
}

// A start after a handover that finished (the broker drained and was never undrained) opens a
// fresh broker; a take-back (undrained) keeps it.
#[gpui::test]
fn a_start_keeps_only_a_broker_that_was_never_drained_or_was_taken_back(cx: &mut TestAppContext) {
    let world = World::new();
    let project = world.project(
        cx,
        "p",
        host(1),
        vec![pool("jobs", PoolKind::Rw, 1)],
        vec![],
    );
    assert!(crate::keeps_broker_on_start(&project.broker));
    let drained = project.broker.drain();
    cx.run_until_parked();
    cx.foreground_executor().block_on(drained);
    assert!(!crate::keeps_broker_on_start(&project.broker));
    project.broker.undrain();
    assert!(crate::keeps_broker_on_start(&project.broker));
}

#[test]
fn a_new_commits_pools_file_gives_its_project_and_machine_pools() {
    let text = "schema = 1\n[[pool]]\nname = \"jobs\"\nkind = \"rw\"\n\n[[pool]]\nname = \"gpu\"\nkind = \"mutex\"\nscope = \"machine\"\n";
    let defaults = crate::DeclDefaults { settle_seconds: 5 };
    let (project, machine) = crate::pool_configs(text, defaults, "p", None);
    assert_eq!(
        project
            .iter()
            .map(|config| config.name.as_str())
            .collect::<Vec<_>>(),
        ["jobs"]
    );
    assert_eq!(
        machine
            .iter()
            .map(|config| config.name.as_str())
            .collect::<Vec<_>>(),
        ["gpu"]
    );
    assert_eq!(
        crate::pool_configs("", defaults, "p", None),
        (vec![], vec![])
    );
}

/// A profile that sizes `jobs` and moves the `disk` guard's figure and path, for project `p`
/// only.
struct SizingProfile;

impl crate::PoolsProfileSource for SizingProfile {
    fn name(&self, project: &str) -> Option<String> {
        (project == "p").then(|| "work".to_string())
    }

    fn pool_size(&self, project: &str, pool: &str) -> Option<u32> {
        (project == "p" && pool == "jobs").then_some(4)
    }

    fn guard(&self, project: &str, pool: &str) -> Option<bongos_pools_model::GuardFigure> {
        (project == "p").then(|| bongos_pools_model::GuardFigure {
            figure: if pool == "disk" { 50.0 } else { 9.0 },
            path: (pool == "disk").then(|| "/scratch".to_string()),
        })
    }
}

#[test]
fn the_profile_sizes_pools_and_moves_guard_figures_over_the_declaration() {
    use bongos_pools_model::GuardCheck;
    let text = "schema = 1\n[[pool]]\nname = \"jobs\"\nkind = \"slots\"\nsize = 2\nguard = { free_memory_gb = 4 }\n\n[[pool]]\nname = \"disk\"\nkind = \"slots\"\nsize = 1\nguard = { free_disk_gb = 20, path = \"/data\" }\n\n[[pool]]\nname = \"swap\"\nkind = \"slots\"\nsize = 3\nguard = { script = \"pools/scripts/enough-swap\" }\n";
    let defaults = crate::DeclDefaults { settle_seconds: 5 };
    let profile = SizingProfile;
    let (configs, _) = crate::pool_configs(text, defaults, "p", Some(&profile));
    let of = |name: &str| configs.iter().find(|config| config.name == name).unwrap();
    assert_eq!(of("jobs").size, 4);
    assert_eq!(of("jobs").guard, Some(GuardCheck::FreeMemoryGb(9.0)));
    assert_eq!(of("disk").size, 1);
    assert_eq!(
        of("disk").guard,
        Some(GuardCheck::FreeDiskGb {
            gb: 50.0,
            path: Some("/scratch".to_string()),
        })
    );
    assert_eq!(of("swap").size, 3);
    assert_eq!(
        of("swap").guard,
        Some(GuardCheck::Script("pools/scripts/enough-swap".to_string()))
    );

    // Another project, or no profile, keeps the declared values.
    for (project, profile) in [
        ("q", Some(&profile as &dyn crate::PoolsProfileSource)),
        ("p", None),
    ] {
        let (configs, _) = crate::pool_configs(text, defaults, project, profile);
        let jobs = configs.iter().find(|config| config.name == "jobs").unwrap();
        assert_eq!(jobs.size, 2);
        assert_eq!(jobs.guard, Some(GuardCheck::FreeMemoryGb(4.0)));
    }
}

#[gpui::test]
fn nothing_is_registered_until_a_profile_registers(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert!(crate::PoolsProfiles::get(cx).is_none());
        crate::PoolsProfiles::register(Rc::new(SizingProfile), cx);
        let registered = crate::PoolsProfiles::get(cx).unwrap();
        assert_eq!(registered.name("p"), Some("work".to_string()));
        assert_eq!(registered.pool_size("p", "jobs"), Some(4));
        assert_eq!(registered.pool_size("q", "jobs"), None);
    });
}

// A lane job's hold let go while its run waits is asked for again in line behind the request
// that took the pool meanwhile, held as the job's again, and released at the job's end.
#[gpui::test]
async fn a_jobs_released_hold_comes_back_through_its_queue_and_goes_at_its_end(
    cx: &mut TestAppContext,
) {
    let world = World::new();
    let (project, jobs, _) = pools_with_table(&world, cx, &shared_jobs(1));
    let bench = LaneBench::new("p", &shared_jobs(1), &["a"]);
    let _started = bench.start(cx).await;
    let run = bench.run_of("a");
    assert_eq!(jobs.job_pools(&run), ["jobs"]);

    let (needs, label) = jobs.release_job(&run, &|_| true);
    assert_eq!(
        needs
            .iter()
            .map(|need| need.pool.as_str())
            .collect::<Vec<_>>(),
        ["jobs"]
    );
    cx.run_until_parked();
    assert!(jobs_rows(&project).0.is_empty());
    assert!(jobs.job_pools(&run).is_empty());
    assert!(jobs.release_job(&run, &|_| true).0.is_empty());

    // The release check takes `jobs` meanwhile; the job's ask waits behind it.
    let check = watch(cx, project.broker.acquire(release_check()));
    cx.run_until_parked();
    let check = lease(&check);
    let asking = jobs.reacquire_job(&project.broker, &run, needs, label);
    let answer: Rc<RefCell<Option<Result<(), crate::Refused>>>> = Rc::default();
    let into = answer.clone();
    cx.foreground_executor()
        .spawn(async move { *into.borrow_mut() = Some(asking.await) })
        .detach();
    cx.run_until_parked();
    assert_eq!(jobs_rows(&project).1, [run.as_str()]);
    assert!(answer.borrow().is_none());
    drop(check);
    cx.run_until_parked();
    assert_eq!(*answer.borrow(), Some(Ok(())));
    assert_eq!(jobs_rows(&project).0, [run.as_str()]);
    assert_eq!(jobs.job_pools(&run), ["jobs"]);

    // The job's end lets it go as before.
    bench.finish("a", cx);
    assert!(jobs_rows(&project).0.is_empty());
    assert!(jobs.job_pools(&run).is_empty());
}

// A job holding `jobs` and `disk` lets go of `jobs` only, gets it back (its `disk` hold kept from
// before), and a later wait that releases everything frees both pools, the kept hold too.
#[gpui::test]
async fn releasing_all_after_a_reacquire_frees_the_kept_holds_too(cx: &mut TestAppContext) {
    let world = World::new();
    let table = "schema = 1\n[[kind]]\nname = \"build\"\ncount = 1\n[kind.binding]\npools = [\"jobs\", \"disk\"]\n";
    let brokers = PoolsForChecks::new();
    let project = world.project(
        cx,
        "p",
        host(1),
        vec![pool("jobs", PoolKind::Rw, 1), pool("disk", PoolKind::Rw, 1)],
        vec![],
    );
    brokers.insert(project.broker.clone());
    let answered = table.to_string();
    let jobs = JobPools::new(
        brokers,
        Rc::new(move |_project, _commit, _cx| Task::ready(Ok(Some(answered.clone())))),
        cx.foreground_executor().clone(),
    );
    cx.update(|cx| jobs.install(cx));
    let holders = |pool: &str| -> Vec<String> {
        let (table, _) = project.broker.tables();
        table.pools[pool]
            .holds
            .iter()
            .map(|hold| hold.holder.path.owner.0.clone())
            .collect()
    };
    let bench = LaneBench::new("p", table, &["a"]);
    let _started = bench.start(cx).await;
    let run = bench.run_of("a");
    assert_eq!(jobs.job_pools(&run), ["disk", "jobs"]);

    // The first wait lets go of `jobs` only, and gets it back.
    let (needs, label) = jobs.release_job(&run, &|pool| pool == "jobs");
    cx.run_until_parked();
    assert!(holders("jobs").is_empty());
    assert_eq!(holders("disk"), [run.as_str()]);
    let asking = jobs.reacquire_job(&project.broker, &run, needs, label);
    asking.await.unwrap();
    cx.run_until_parked();
    assert_eq!(jobs.job_pools(&run), ["disk", "jobs"]);

    // A second wait past the hold limit releases everything: both pools are free.
    let (needs, _) = jobs.release_job(&run, &|_| true);
    let mut released: Vec<&str> = needs.iter().map(|need| need.pool.as_str()).collect();
    released.sort();
    assert_eq!(released, ["disk", "jobs"]);
    cx.run_until_parked();
    assert!(holders("jobs").is_empty());
    assert!(holders("disk").is_empty());
    assert!(jobs.job_pools(&run).is_empty());

    bench.finish("a", cx);
    assert!(holders("jobs").is_empty() && holders("disk").is_empty());
}
