use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use bongos_lanes_model::{
    Author, EdgeKind, JobRecord, LaneId, LaneState, LaneTable, LanesState, OpenTodo, OwnerRecord,
    OwnerState, PickEdge, PickGraph, PickTask, Problem, RunSubject, TaskId, TaskState, WaitReason,
    parse,
};
use bongos_project_repo::StateWriter;
use bongos_workflow::lifecycle::RefusalKind;
use bongos_workflow::{Refusal, RunId, RunStatus, StartRequest, StartSubject, WorkflowEvent};
use bongos_workflow_model::record::StartedBy;
use bongos_workflow_model::{UnattendedChoice, UnattendedSource};
use futures::channel::oneshot;
use gpui::{App, TestAppContext};
use tempfile::TempDir;

use crate::dispatcher::{
    AheadLanding, DispatcherRecord, JobCommit, JobDefinitionPolicy, JobEngine, JobSetup, Lanes,
    LanesHost, LanesParts, LanesStarted, NOTHING_READY, StartLanes, VerifiedCommitPolicy,
    put_dispatcher,
};
use crate::lane_control::RunEnd;
use crate::staleness::{Staleness, StalenessCheck};
use crate::store::{put_lane, put_owner, read_state, read_state_in};
use crate::task_trees::LaneTreeSetup;
use crate::test_support::{SINCE, tree, writer};

const DISPATCHER_RUN: &str = "0190dispatcher";

/// The time between two timed snapshots of a running job, in the tests.
pub(crate) const SNAPSHOT_INTERVAL: Duration = Duration::from_secs(60);

pub(crate) struct TestHost {
    project: String,
    writer: Arc<StateWriter>,
    table: String,
    graph: RefCell<PickGraph>,
    /// The next graph snapshots that write to the store first, as another writer would.
    writes_on_graph: Cell<usize>,
    live_hosts: RefCell<BTreeSet<String>>,
    /// Job preparations wait until released.
    pub(crate) gated: Cell<bool>,
    gates: RefCell<Vec<oneshot::Sender<Result<JobSetup, WaitReason>>>>,
    /// Job preparations fail with this.
    setup_error: RefCell<Option<WaitReason>>,
    /// The overlap check of the lane locations fails with these.
    overlap: RefCell<Option<Vec<Problem>>>,
    /// The recorded graph stamp at every commit.
    stamp: RefCell<Option<bongos_lanes_model::StampFile>>,
    /// What every job's preparation offers of the lane's trees outside the job.
    pub(crate) lane_trees: RefCell<Option<LaneTreeSetup>>,
    /// The lane table at a commit, where it differs from `table`.
    tables: RefCell<BTreeMap<String, String>>,
    /// Every staleness check asked for, in order.
    staleness_checks: RefCell<Vec<StalenessCheck>>,
    /// What every staleness script answers.
    staleness: RefCell<Result<Staleness, String>>,
    /// Every snapshot after a job end: the lane, the job's run and how it ended.
    snapshots: RefCell<Vec<(LaneId, String, RunStatus)>>,
    /// An ahead job's landings resolve only when the test sends what they came to.
    pub(crate) landing_gated: Cell<bool>,
    landing_gates: RefCell<Vec<(String, oneshot::Sender<AheadLanding>)>>,
    /// The project's authority, when a test gives it one.
    pub(crate) authority: RefCell<Option<crate::remote_claims::LanesAuthority>>,
    /// The graph is not loaded: every snapshot answers none.
    pub(crate) no_graph: Cell<bool>,
    /// Runs once at the next graph snapshot, as another writer of the store would.
    pub(crate) on_graph: RefCell<Option<Box<dyn FnOnce(&StateWriter)>>>,
    /// What `now` answers instead of [`SINCE`], when a test moves the clock.
    pub(crate) now: RefCell<Option<String>>,
    /// The trees every job's preparation runs it in.
    pub(crate) job_trees: RefCell<Option<crate::JobTrees>>,
    /// Where every task's branch syncs, when a test gives one.
    pub(crate) sync_target: RefCell<Option<(bongos_work_engine::branch_sync::SyncTarget, String)>>,
    /// Every task branch a job's end gave back: the lane, the task and what the push came to.
    pub(crate) given_back: RefCell<Vec<(LaneId, TaskId, Result<(), String>)>>,
    /// Told at each give-back.
    pub(crate) given_back_waiters: RefCell<Vec<oneshot::Sender<()>>>,
    /// Runs at each give-back, before the dispatcher goes on: what a process that died right
    /// after the push answered would leave.
    pub(crate) on_given_back: RefCell<Option<Box<dyn Fn()>>>,
    /// The checkout of the project's only repository, when a test gives it one.
    pub(crate) repository: RefCell<Option<std::path::PathBuf>>,
}

/// A policy that answers every job with one commit decision.
struct FixedPolicy(JobCommit);

impl JobDefinitionPolicy for FixedPolicy {
    fn commit_for_job(&self, lane: Option<&LaneId>, master: &str) -> JobCommit {
        match lane {
            Some(_) => self.0.clone(),
            None => JobCommit::Use(master.to_string()),
        }
    }
}

impl LanesHost for TestHost {
    fn project_id(&self) -> String {
        self.project.clone()
    }

    fn is_repository_project(&self) -> bool {
        true
    }

    fn lane_table(&self, commit: &str) -> Result<LaneTable, String> {
        let table = match self.tables.borrow().get(commit) {
            Some(table) => format!("schema = 1\n{table}"),
            None => self.table.clone(),
        };
        parse(&table).map_err(|error| error.message)
    }

    fn staleness(
        &self,
        check: StalenessCheck,
        _cx: &mut App,
    ) -> gpui::Task<Result<Staleness, String>> {
        self.staleness_checks.borrow_mut().push(check);
        gpui::Task::ready(self.staleness.borrow().clone())
    }

    fn authority(&self) -> Option<crate::remote_claims::LanesAuthority> {
        self.authority.borrow().clone()
    }

    fn claim_waiter(&self, _cx: &App) -> Arc<dyn bongos_project_repo::RetryWaiter> {
        Arc::new(crate::test_support::InstantWaiter::default())
    }

    fn snapshot_after_job(&self, lane: &LaneId, run: &str, status: RunStatus, _cx: &mut App) {
        self.snapshots
            .borrow_mut()
            .push((lane.clone(), run.to_string(), status));
    }

    fn ahead_landing(&self, run: &str, cx: &mut App) -> gpui::Task<AheadLanding> {
        if !self.landing_gated.get() {
            return gpui::Task::ready(AheadLanding::Nothing);
        }
        let (sender, receiver) = oneshot::channel();
        self.landing_gates
            .borrow_mut()
            .push((run.to_string(), sender));
        cx.foreground_executor().spawn(async move {
            receiver
                .await
                .unwrap_or_else(|_| AheadLanding::Refused("gate dropped".to_string()))
        })
    }

    fn check_locations(
        &self,
        _table: &LaneTable,
        _lanes: &[LaneId],
        _cx: &App,
    ) -> Result<(), Vec<Problem>> {
        match self.overlap.borrow().clone() {
            Some(problems) => Err(problems),
            None => Ok(()),
        }
    }

    fn stamp(&self, _commit: &str) -> Result<Option<bongos_lanes_model::StampFile>, String> {
        Ok(self.stamp.borrow().clone())
    }

    fn graph(&self, _cx: &App) -> Option<PickGraph> {
        if self.no_graph.get() {
            return None;
        }
        let hook = self.on_graph.borrow_mut().take();
        if let Some(hook) = hook {
            hook(&self.writer);
        }
        let left = self.writes_on_graph.get();
        if left > 0 {
            self.writes_on_graph.set(left - 1);
            self.writer
                .transact(|tx| {
                    tx.kv("test")
                        .put("moved", toml::Value::Integer(left as i64))
                })
                .unwrap();
        }
        Some(self.graph.borrow().clone())
    }

    fn host_id(&self) -> String {
        "this-host".to_string()
    }

    fn project_repository(&self, name: Option<&str>, _cx: &App) -> Option<std::path::PathBuf> {
        name.is_none()
            .then(|| self.repository.borrow().clone())
            .flatten()
    }

    fn repository_count(&self, _cx: &App) -> usize {
        usize::from(self.repository.borrow().is_some())
    }

    fn host_live(&self, host: &str) -> bool {
        self.live_hosts.borrow().contains(host)
    }

    fn now(&self) -> String {
        self.now
            .borrow()
            .clone()
            .unwrap_or_else(|| SINCE.to_string())
    }

    fn reevaluate_interval(&self, _cx: &App) -> Duration {
        Duration::from_secs(60)
    }

    fn snapshot_interval(&self, _cx: &mut App) -> gpui::Task<Duration> {
        gpui::Task::ready(SNAPSHOT_INTERVAL)
    }

    fn task_sync_target(
        &self,
        _task: &TaskId,
        _cx: &App,
    ) -> Option<(bongos_work_engine::branch_sync::SyncTarget, String)> {
        self.sync_target.borrow().clone()
    }

    fn branch_given_back(
        &self,
        lane: &LaneId,
        task: &TaskId,
        pushed: Result<(), String>,
        _cx: &mut App,
    ) {
        if let Some(hook) = self.on_given_back.borrow().as_ref() {
            hook();
        }
        self.given_back
            .borrow_mut()
            .push((lane.clone(), task.clone(), pushed));
        for waiter in self.given_back_waiters.borrow_mut().drain(..) {
            waiter.send(()).ok();
        }
    }

    fn prepare_job(
        &self,
        _lane: &LaneId,
        _job: &JobRecord,
        cx: &mut App,
    ) -> gpui::Task<Result<JobSetup, WaitReason>> {
        if let Some(reason) = self.setup_error.borrow().clone() {
            return gpui::Task::ready(Err(reason));
        }
        if !self.gated.get() {
            return gpui::Task::ready(Ok(JobSetup {
                lane_trees: self.lane_trees.borrow().clone(),
                trees: self.job_trees.borrow().clone(),
                ..JobSetup::default()
            }));
        }
        let (sender, receiver) = oneshot::channel();
        self.gates.borrow_mut().push(sender);
        cx.foreground_executor().spawn(async move {
            receiver
                .await
                .unwrap_or_else(|_| Err(WaitReason::Other("gate dropped".to_string())))
        })
    }
}

impl TestHost {
    /// Resolves the landings of every ahead run waiting on them with `landing`; returns their
    /// runs.
    pub(crate) fn resolve_landings(&self, landing: AheadLanding) -> Vec<String> {
        self.landing_gates
            .borrow_mut()
            .drain(..)
            .map(|(run, gate)| {
                gate.send(landing.clone()).ok();
                run
            })
            .collect()
    }

    /// The runs whose landing wait is still listening, in order.
    pub(crate) fn listening_landings(&self) -> Vec<String> {
        self.landing_gates
            .borrow()
            .iter()
            .filter(|(_, gate)| !gate.is_canceled())
            .map(|(run, _)| run.clone())
            .collect()
    }

    pub(crate) fn release(&self) {
        for gate in self.gates.borrow_mut().drain(..) {
            gate.send(Ok(JobSetup::default())).ok();
        }
    }
}

type Observer = Box<dyn Fn(&WorkflowEvent, &mut App)>;

/// The run engine of the tests: it records every start with the lanes state at that moment and
/// keeps each run's status, which the test changes.
pub(crate) struct FakeEngine {
    writer: Arc<StateWriter>,
    /// Every job start, in order, with the lanes state the store held when it was asked.
    pub(crate) jobs: RefCell<Vec<(StartRequest, LanesState)>>,
    dispatcher_starts: RefCell<Vec<StartRequest>>,
    status: RefCell<BTreeMap<String, (String, RunStatus)>>,
    /// Runs with a record on disk that the engine did not load (a damaged log, say).
    pub(crate) unloaded: RefCell<BTreeSet<String>>,
    limits: BTreeMap<String, u32>,
    /// The next job start is refused with this.
    pub(crate) refuse: RefCell<Option<Refusal>>,
    observers: RefCell<Vec<Rc<Observer>>>,
    /// Every end of the dispatcher's run.
    ends: RefCell<Vec<(String, RunEnd, String)>>,
    /// Every run cancelled through the engine, in order.
    cancelled: RefCell<Vec<String>>,
    /// Called at each cancel, before the run's status changes.
    on_cancel: RefCell<Option<Box<dyn Fn(&str)>>>,
    /// The runs an interruption stopped, which wait for a resume.
    pub(crate) interrupted: RefCell<BTreeSet<String>>,
    /// Every resume, in order, with the run's interruption record the store held at that moment.
    pub(crate) resumes: RefCell<Vec<(String, Option<crate::recovery::InterruptionRecord>)>>,
    /// Every call that closes a run: `interrupt <run>`, `end <run> <note>`, in order.
    pub(crate) closes: RefCell<Vec<String>>,
    /// The fresh run worktree every job's run gets, when set.
    pub(crate) run_worktree: RefCell<Option<bongos_work_engine::branch_sync::RunWork>>,
    /// How many tasks each run's landed graph edits created.
    pub(crate) created: RefCell<BTreeMap<String, u32>>,
}

impl JobEngine for FakeEngine {
    fn run_worktree(&self, run: &str) -> Option<bongos_work_engine::branch_sync::RunWork> {
        self.status
            .borrow()
            .contains_key(run)
            .then(|| self.run_worktree.borrow().clone())
            .flatten()
    }

    fn start(&self, request: StartRequest, _cx: &mut App) -> Result<RunId, Refusal> {
        if matches!(request.subject, StartSubject::Project { .. }) && request.run_id.is_none() {
            self.dispatcher_starts.borrow_mut().push(request);
            return Ok(DISPATCHER_RUN.to_string());
        }
        let seen = self.writer.read(read_state).unwrap();
        self.jobs.borrow_mut().push((request.clone(), seen));
        if let Some(refusal) = self.refuse.borrow_mut().take() {
            return Err(refusal);
        }
        let run = request.run_id.clone().unwrap();
        self.status
            .borrow_mut()
            .insert(run.clone(), (request.workflow.unwrap(), RunStatus::Running));
        Ok(run)
    }

    fn knows(&self, run: &str) -> bool {
        self.status.borrow().contains_key(run)
    }

    fn has_record(&self, run: &str, _cx: &App) -> bool {
        self.knows(run) || self.unloaded.borrow().contains(run)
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
        self.limits.get(workflow).copied()
    }

    fn run_created(&self, run: &str) -> Option<u32> {
        self.knows(run)
            .then(|| self.created.borrow().get(run).copied().unwrap_or(0))
    }

    fn observe(&self, f: Observer, _cx: &mut App) {
        self.observers.borrow_mut().push(Rc::new(f));
    }

    fn end_dispatcher(&self, run: &str, end: RunEnd, note: &str, _cx: &mut App) {
        // Like the engine's cancel, a cancelled end closes the run; a succeeded one leaves it active.
        if end == RunEnd::Cancelled
            && let Some(entry) = self.status.borrow_mut().get_mut(run)
        {
            entry.1 = RunStatus::Cancelled;
        }
        self.closes.borrow_mut().push(format!("end {run} {note}"));
        self.ends
            .borrow_mut()
            .push((run.to_string(), end, note.to_string()));
    }

    fn interrupted(&self, run: &str) -> bool {
        self.interrupted.borrow().contains(run)
    }

    fn resume_run(&self, run: &str, cx: &mut App) -> Result<(), String> {
        if !self.interrupted.borrow_mut().remove(run) {
            return Err(format!("run {run} is not interrupted"));
        }
        let record = self
            .writer
            .read(|read| crate::recovery::read_interruption(read, run))
            .unwrap();
        self.resumes.borrow_mut().push((run.to_string(), record));
        self.set(run, RunStatus::Running, cx);
        Ok(())
    }

    fn interrupt_run(&self, run: &str, _cx: &mut App) {
        self.closes.borrow_mut().push(format!("interrupt {run}"));
    }

    fn cancel_run(&self, run: &str, cx: &mut App) -> Result<(), String> {
        if let Some(on_cancel) = self.on_cancel.borrow().as_ref() {
            on_cancel(run);
        }
        self.cancelled.borrow_mut().push(run.to_string());
        self.set(run, RunStatus::Cancelled, cx);
        Ok(())
    }
}

impl FakeEngine {
    /// The engine knows run `run` of `workflow` at `status`, as one an earlier process started.
    pub(crate) fn know(&self, run: &str, workflow: &str, status: RunStatus) {
        self.status
            .borrow_mut()
            .insert(run.to_string(), (workflow.to_string(), status));
    }

    /// The run's status becomes `status`, and every observer hears it.
    fn set(&self, run: &str, status: RunStatus, cx: &mut App) {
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

    /// The task of each job start, in order.
    pub(crate) fn job_tasks(&self) -> Vec<String> {
        self.jobs
            .borrow()
            .iter()
            .map(|(request, _)| request.task_id().unwrap_or_default().to_string())
            .collect()
    }
}

pub(crate) struct Harness {
    _root: TempDir,
    pub(crate) writer: Arc<StateWriter>,
    pub(crate) host: Rc<TestHost>,
    pub(crate) engine: Rc<FakeEngine>,
    lanes: Lanes,
}

pub(crate) fn harness(table: &str, graph: PickGraph, limits: &[(&str, u32)]) -> Harness {
    harness_with(table, graph, limits, Rc::new(VerifiedCommitPolicy))
}

/// The run engine of the tests over `writer`, with the instance limits `limits`.
fn fake_engine(writer: &Arc<StateWriter>, limits: &[(&str, u32)]) -> Rc<FakeEngine> {
    Rc::new(FakeEngine {
        writer: writer.clone(),
        jobs: RefCell::new(Vec::new()),
        dispatcher_starts: RefCell::new(Vec::new()),
        status: RefCell::new(BTreeMap::new()),
        unloaded: RefCell::new(BTreeSet::new()),
        limits: limits
            .iter()
            .map(|(name, limit)| (name.to_string(), *limit))
            .collect(),
        refuse: RefCell::new(None),
        observers: RefCell::new(Vec::new()),
        ends: RefCell::new(Vec::new()),
        cancelled: RefCell::new(Vec::new()),
        on_cancel: RefCell::new(None),
        interrupted: RefCell::new(BTreeSet::new()),
        resumes: RefCell::new(Vec::new()),
        closes: RefCell::new(Vec::new()),
        run_worktree: RefCell::new(None),
        created: RefCell::new(BTreeMap::new()),
    })
}

/// A harness of the project `project`, with its own store.
pub(crate) fn harness_in(project: &str, table: &str, graph: PickGraph) -> Harness {
    harness_of(project, table, graph, &[], Rc::new(VerifiedCommitPolicy))
}

fn harness_with(
    table: &str,
    graph: PickGraph,
    limits: &[(&str, u32)],
    policy: Rc<dyn JobDefinitionPolicy>,
) -> Harness {
    harness_of("project-1", table, graph, limits, policy)
}

fn harness_of(
    project: &str,
    table: &str,
    graph: PickGraph,
    limits: &[(&str, u32)],
    policy: Rc<dyn JobDefinitionPolicy>,
) -> Harness {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    writer
        .transact(|tx| tx.set_verified_commit("c1", Arc::new(tree(&[]))))
        .unwrap();
    let host = Rc::new(TestHost {
        project: project.to_string(),
        writer: writer.clone(),
        table: format!("schema = 1\n{table}"),
        graph: RefCell::new(graph),
        writes_on_graph: Cell::new(0),
        live_hosts: RefCell::new(BTreeSet::new()),
        gated: Cell::new(false),
        gates: RefCell::new(Vec::new()),
        setup_error: RefCell::new(None),
        overlap: RefCell::new(None),
        stamp: RefCell::new(None),
        lane_trees: RefCell::new(None),
        tables: RefCell::new(BTreeMap::new()),
        staleness_checks: RefCell::new(Vec::new()),
        staleness: RefCell::new(Ok(Staleness::Fresh)),
        snapshots: RefCell::new(Vec::new()),
        landing_gated: Cell::new(false),
        landing_gates: RefCell::new(Vec::new()),
        authority: RefCell::new(None),
        no_graph: Cell::new(false),
        on_graph: RefCell::new(None),
        now: RefCell::new(None),
        job_trees: RefCell::new(None),
        sync_target: RefCell::new(None),
        given_back: RefCell::new(Vec::new()),
        given_back_waiters: RefCell::new(Vec::new()),
        on_given_back: RefCell::new(None),
        repository: RefCell::new(None),
    });
    let engine = fake_engine(&writer, limits);
    let lanes = Lanes::new(LanesParts {
        host: host.clone(),
        engine: engine.clone(),
        policy,
        writer: writer.clone(),
    });
    Harness {
        _root: root,
        writer,
        host,
        engine,
        lanes,
    }
}

pub(crate) fn start_request() -> StartLanes {
    StartLanes {
        bound: None,
        max_jobs: None,
        unattended: None,
        only_kind: None,
        by: Author::Person("kim".to_string()),
    }
}

pub(crate) async fn start(
    harness: &Harness,
    request: StartLanes,
    cx: &mut TestAppContext,
) -> LanesStarted {
    let task = cx.update(|cx| harness.lanes.start(request, cx));
    let started = task.await.unwrap();
    cx.run_until_parked();
    started
}

impl Harness {
    pub(crate) fn state(&self) -> LanesState {
        self.writer.read(read_state).unwrap()
    }

    pub(crate) fn lane(&self, kind: &str, index: u32) -> bongos_lanes_model::LaneRecord {
        self.state().lanes[&LaneId::new(kind, index)].clone()
    }

    /// The run id of the job of the lane that works on `task`.
    pub(crate) fn run_of(&self, task: &str) -> String {
        self.state()
            .lanes
            .values()
            .filter_map(|lane| lane.job.as_ref())
            .find(|job| job.subject == bongos_lanes_model::RunSubject::Task(TaskId::new(task)))
            .map(|job| job.run_id.clone())
            .unwrap_or_else(|| panic!("no lane works on {task}"))
    }

    pub(crate) fn set_run(&self, task: &str, status: RunStatus, cx: &mut TestAppContext) {
        let run = self.run_of(task);
        cx.update(|cx| self.engine.set(&run, status, cx));
        cx.run_until_parked();
    }

    pub(crate) fn update_graph(&self, f: impl FnOnce(&mut Vec<PickTask>)) {
        let graph = self.host.graph.borrow().clone();
        let top = graph.top().to_vec();
        let mut tasks: Vec<PickTask> = graph.walk().cloned().collect();
        f(&mut tasks);
        *self.host.graph.borrow_mut() = PickGraph::new(top, tasks);
    }
}

/// A ready leaf whose open todo runs workflow `w`.
pub(crate) fn leaf(id: &str) -> PickTask {
    let mut task = PickTask::leaf(id);
    task.open_todo = Some(OpenTodo {
        index: 0,
        name: "implement".to_string(),
        workflow: Some("w".to_string()),
    });
    task
}

fn tagged(id: &str, tags: &[&str]) -> PickTask {
    let mut task = leaf(id);
    task.areas = tags.iter().map(|tag| tag.to_string()).collect();
    task
}

fn after(mut task: PickTask, target: &str) -> PickTask {
    task.edges.push(PickEdge {
        kind: EdgeKind::After,
        target: TaskId::new(target),
        unblock: "merged".to_string(),
        reached: false,
        progress: "in-progress; needs merged".to_string(),
    });
    task
}

fn graph(tasks: Vec<PickTask>) -> PickGraph {
    let top = tasks.iter().map(|task| task.id.clone()).collect();
    PickGraph::new(top, tasks)
}

pub(crate) fn finish(tasks: &mut [PickTask], id: &str) {
    for task in tasks.iter_mut() {
        if task.id.0 == id {
            task.state = TaskState::Done;
            task.open_todo = None;
        }
        for edge in &mut task.edges {
            if edge.target.0 == id {
                edge.reached = true;
            }
        }
    }
}

pub(crate) fn builds(count: u32) -> String {
    format!("[[kind]]\nname = \"build\"\ncount = {count}\n")
}

#[gpui::test]
async fn first_start_creates_every_lane_idle_with_its_reason(cx: &mut TestAppContext) {
    let mut held = leaf("a");
    held.held = Some("restore in progress".to_string());
    let table = format!("{}[[kind]]\nname = \"docs\"\ncount = 1\n", builds(2));
    let harness = harness(&table, graph(vec![held]), &[]);

    let started = start(&harness, start_request(), cx).await;

    assert_eq!(started.run_id, DISPATCHER_RUN);
    assert!(!started.attached);
    let dispatcher_starts = harness.engine.dispatcher_starts.borrow();
    assert_eq!(dispatcher_starts.len(), 1);
    assert_eq!(
        dispatcher_starts[0].subject,
        StartSubject::Project {
            id: "project-1".to_string()
        }
    );
    assert_eq!(dispatcher_starts[0].workflow.as_deref(), Some("lanes"));
    let state = harness.state();
    let ids: Vec<String> = state.lanes.keys().map(ToString::to_string).collect();
    assert_eq!(ids, ["build-1", "build-2", "docs-1"]);
    for lane in state.lanes.values() {
        assert_eq!(lane.state, LaneState::Idle, "{}", lane.id());
        assert_eq!(
            lane.reason,
            Some(WaitReason::Held {
                reason: "restore in progress".to_string()
            }),
            "{}",
            lane.id()
        );
    }
    assert!(harness.engine.jobs.borrow().is_empty());
    let record: DispatcherRecord = harness
        .writer
        .transact(crate::dispatcher::dispatcher_record)
        .unwrap()
        .unwrap();
    assert_eq!(record.run_id, DISPATCHER_RUN);
    assert_eq!(record.host, "this-host");
}

#[gpui::test]
async fn start_attaches_to_the_dispatcher_of_a_live_host(cx: &mut TestAppContext) {
    let harness = harness(&builds(1), graph(vec![leaf("a")]), &[]);
    harness
        .host
        .live_hosts
        .borrow_mut()
        .insert("other-host".to_string());
    harness
        .writer
        .transact(|tx| {
            put_dispatcher(
                tx,
                &DispatcherRecord {
                    run_id: "0190running".to_string(),
                    host: "other-host".to_string(),
                    started: SINCE.to_string(),
                    by: Author::System,
                    bound: None,
                    unattended: None,
                    definition_commit: None,
                    table_commit: None,
                    table_wait: None,
                    stopped_by: None,
                    ended: None,
                },
            )
        })
        .unwrap();

    let started = start(&harness, start_request(), cx).await;

    assert!(started.attached);
    assert_eq!(started.run_id, "0190running");
    assert!(started.dispatcher.is_none());
    assert!(harness.engine.dispatcher_starts.borrow().is_empty());
    assert!(harness.state().lanes.is_empty());
}

#[gpui::test]
async fn a_bounded_start_that_attaches_keeps_its_bound_and_says_lanes_already_run(
    cx: &mut TestAppContext,
) {
    let harness = harness(&builds(1), graph(vec![leaf("a")]), &[]);
    harness
        .host
        .live_hosts
        .borrow_mut()
        .insert("other-host".to_string());
    harness
        .writer
        .transact(|tx| {
            put_dispatcher(
                tx,
                &DispatcherRecord {
                    run_id: "0190running".to_string(),
                    host: "other-host".to_string(),
                    started: SINCE.to_string(),
                    by: Author::System,
                    bound: None,
                    unattended: None,
                    definition_commit: None,
                    table_commit: None,
                    table_wait: None,
                    stopped_by: None,
                    ended: None,
                },
            )
        })
        .unwrap();

    let request = StartLanes {
        bound: Some(bongos_lanes_model::PickBound::Within(
            bongos_lanes_model::TaskId::new("0193"),
        )),
        ..start_request()
    };
    let started = start(&harness, request, cx).await;

    assert!(started.attached);
    assert_eq!(started.run_id, "0190running");
    assert!(started.dispatcher.is_none());
    assert_eq!(
        started.unapplied_bound,
        Some(bongos_lanes_model::PickBound::Within(
            bongos_lanes_model::TaskId::new("0193")
        ))
    );
    let text = crate::host::started_message(&started);
    assert!(
        text.starts_with("Lanes already run (run 0190running)"),
        "{text}"
    );
    assert!(text.contains("within 0193"), "{text}");
    // The table the start loaded is what the project's `[locations]` layer answers from.
    let project = harness.host.project.clone();
    assert!(
        cx.update(|cx| crate::LaneTables::get(&project, cx))
            .is_some()
    );
    assert!(harness.engine.dispatcher_starts.borrow().is_empty());
}

// Three lanes busy at once.
#[gpui::test]
async fn three_lanes_take_three_tasks_at_once(cx: &mut TestAppContext) {
    let harness = harness(
        &builds(3),
        graph(vec![leaf("a"), leaf("b"), leaf("c")]),
        &[],
    );

    let started = start(&harness, start_request(), cx).await;
    let _dispatcher = started.dispatcher.unwrap();

    assert_eq!(harness.engine.job_tasks(), ["a", "b", "c"]);
    let state = harness.state();
    for (index, task) in [(1, "a"), (2, "b"), (3, "c")] {
        let id = LaneId::new("build", index);
        let lane = &state.lanes[&id];
        assert_eq!(lane.state, LaneState::Running);
        let owner = &state.owners[&TaskId::new(task)];
        assert_eq!(owner.state, OwnerState::Active);
        assert_eq!(owner.lane.as_ref(), Some(&id));
    }
    for (request, _) in harness.engine.jobs.borrow().iter() {
        let lane = request.lane.as_ref().unwrap();
        let record = &state.lanes[&LaneId::parse(&lane.id).unwrap()];
        assert_eq!(
            request.run_id,
            record.job.as_ref().map(|job| job.run_id.clone())
        );
        assert_eq!(request.started_by, StartedBy::Lane);
        assert_eq!(request.parent.as_deref(), Some(DISPATCHER_RUN));
        assert_eq!(request.workflow.as_deref(), Some("w"));
        assert!(matches!(
            request.subject,
            StartSubject::Task {
                todo_index: Some(0),
                ..
            }
        ));
    }
}

// The owner, the lane and the reserved run id are committed before the run is asked for; with
// the start never reached, the job has no run.
#[gpui::test]
async fn the_records_commit_before_the_run_starts(cx: &mut TestAppContext) {
    let harness = harness(&builds(1), graph(vec![leaf("a")]), &[]);
    harness.host.gated.set(true);

    let _started = start(&harness, start_request(), cx).await;

    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Running);
    let run = lane.job.as_ref().unwrap().run_id.clone();
    assert!(harness.engine.jobs.borrow().is_empty());
    assert!(!harness.engine.knows(&run));
    assert_eq!(
        harness.state().owners[&TaskId::new("a")].state,
        OwnerState::Active
    );

    harness.host.release();
    cx.run_until_parked();

    let jobs = harness.engine.jobs.borrow();
    assert_eq!(jobs.len(), 1);
    let (request, seen) = &jobs[0];
    assert_eq!(request.run_id.as_deref(), Some(run.as_str()));
    let seen_lane = &seen.lanes[&LaneId::new("build", 1)];
    assert_eq!(seen_lane.job.as_ref().map(|job| &job.run_id), Some(&run));
    assert_eq!(seen.owners[&TaskId::new("a")].state, OwnerState::Active);
}

// A reserved job that has not started counts toward its workflow's instances.
#[gpui::test]
async fn a_reserved_job_counts_toward_instances(cx: &mut TestAppContext) {
    let harness = harness(&builds(2), graph(vec![leaf("a"), leaf("b")]), &[("w", 1)]);
    harness.host.gated.set(true);

    let _started = start(&harness, start_request(), cx).await;

    assert_eq!(harness.lane("build", 1).state, LaneState::Running);
    let second = harness.lane("build", 2);
    assert_eq!(second.state, LaneState::Idle);
    assert!(
        matches!(
            second.reason,
            Some(WaitReason::InstanceLimit { limit: 1, .. })
        ),
        "{:?}",
        second.reason
    );

    harness.host.release();
    cx.run_until_parked();
    assert_eq!(harness.engine.job_tasks(), ["a"]);
    assert!(matches!(
        harness.lane("build", 2).reason,
        Some(WaitReason::InstanceLimit { active: 1, .. })
    ));

    harness.update_graph(|tasks| finish(tasks, "a"));
    harness.set_run("a", RunStatus::Succeeded, cx);
    harness.host.release();
    cx.run_until_parked();
    assert_eq!(harness.engine.job_tasks(), ["a", "b"]);
}

fn freeing_at_once(exempt: bool) -> Harness {
    let mut table = builds(2);
    if exempt {
        table.push_str("[[exempt]]\ntags = [\"db\"]\n");
    }
    harness(
        &table,
        graph(vec![
            leaf("p"),
            leaf("q"),
            tagged("t1", &["db"]),
            tagged("t2", &["db"]),
        ]),
        &[],
    )
}

/// Both lanes' jobs end in one tick.
fn end_both(harness: &Harness, cx: &mut TestAppContext) {
    harness.update_graph(|tasks| {
        finish(tasks, "p");
        finish(tasks, "q");
    });
    let p = harness.run_of("p");
    let q = harness.run_of("q");
    cx.update(|cx| {
        harness.engine.set(&p, RunStatus::Succeeded, cx);
        harness.engine.set(&q, RunStatus::Succeeded, cx);
    });
    cx.run_until_parked();
}

// Two lanes freeing in one tick with two tasks sharing a tag take one.
#[gpui::test]
async fn two_lanes_freeing_at_once_take_one_of_two_tasks_sharing_a_tag(cx: &mut TestAppContext) {
    let harness = freeing_at_once(false);
    let _started = start(&harness, start_request(), cx).await;
    assert_eq!(harness.engine.job_tasks(), ["p", "q"]);

    end_both(&harness, cx);

    assert_eq!(harness.engine.job_tasks(), ["p", "q", "t1"]);
    let state = harness.state();
    // Both owners turned done and, with no checks owed under them, were cleared.
    for task in ["p", "q"] {
        assert!(!state.owners.contains_key(&TaskId::new(task)), "{task}");
        assert_eq!(history_of(&harness, task), [crate::CLEARED_NO_CHECKS]);
    }
    let running: Vec<_> = state
        .lanes
        .values()
        .filter(|lane| lane.state == LaneState::Running)
        .collect();
    assert_eq!(running.len(), 1);
    let idle: Vec<_> = state
        .lanes
        .values()
        .filter(|lane| lane.state == LaneState::Idle)
        .collect();
    assert_eq!(idle.len(), 1);
    assert!(
        matches!(&idle[0].reason, Some(WaitReason::Area { tag, .. }) if tag == "db"),
        "{:?}",
        idle[0].reason
    );
}

// With an exemption for the tag, both lanes take one.
#[gpui::test]
async fn two_lanes_freeing_at_once_take_both_tasks_with_an_exemption(cx: &mut TestAppContext) {
    let harness = freeing_at_once(true);
    let _started = start(&harness, start_request(), cx).await;

    end_both(&harness, cx);

    assert_eq!(harness.engine.job_tasks(), ["p", "q", "t1", "t2"]);
    for lane in harness.state().lanes.values() {
        assert_eq!(lane.state, LaneState::Running, "{}", lane.id());
    }
}

// A failed job halts its lane and task, the other lanes go on, and the halted task
// blocks its area; a retry makes the lane run again.
#[gpui::test]
async fn a_failed_job_halts_its_lane_and_task_and_others_go_on(cx: &mut TestAppContext) {
    let harness = harness(
        &builds(2),
        graph(vec![
            tagged("a", &["x"]),
            tagged("c", &["y"]),
            tagged("d", &["x"]),
        ]),
        &[],
    );
    let _started = start(&harness, start_request(), cx).await;
    assert_eq!(harness.engine.job_tasks(), ["a", "c"]);
    let run_a = harness.run_of("a");

    harness.set_run("a", RunStatus::Failed, cx);

    let halted = harness.lane("build", 1);
    assert_eq!(halted.state, LaneState::Halted);
    assert_eq!(
        halted.reason,
        Some(WaitReason::Failed(format!(
            "run {} failed",
            bongos_lanes_model::short_run(&run_a)
        )))
    );
    let owner = harness.state().owners[&TaskId::new("a")].clone();
    assert_eq!(owner.state, OwnerState::Halted);
    assert_eq!(harness.lane("build", 2).state, LaneState::Running);

    harness.update_graph(|tasks| finish(tasks, "c"));
    harness.set_run("c", RunStatus::Succeeded, cx);

    assert_eq!(harness.engine.job_tasks(), ["a", "c"]);
    let free = harness.lane("build", 2);
    assert_eq!(free.state, LaneState::Idle);
    assert!(
        matches!(&free.reason, Some(WaitReason::Area { tag, with, .. }) if tag == "x" && with.0 == "a"),
        "{:?}",
        free.reason
    );
    assert_eq!(harness.lane("build", 1).state, LaneState::Halted);

    cx.update(|cx| harness.engine.set(&run_a, RunStatus::Running, cx));
    cx.run_until_parked();

    let resumed = harness.lane("build", 1);
    assert_eq!(resumed.state, LaneState::Running);
    assert_eq!(resumed.reason, None);
    let owner = harness.state().owners[&TaskId::new("a")].clone();
    assert_eq!(owner.state, OwnerState::Active);
    assert_eq!(owner.reason, None);
    let history = harness
        .writer
        .read(|read| read.task("a"))
        .unwrap()
        .unwrap()
        .history;
    let events: Vec<String> = history.into_iter().map(|entry| entry.event).collect();
    let short = bongos_lanes_model::short_run(&run_a);
    assert_eq!(
        events,
        [
            format!("run {short} halted"),
            format!("resumed by retry of run {short}")
        ]
    );
}

// The unattended choice and its source; with nothing set it is the project's, true.
#[gpui::test]
async fn a_job_records_the_unattended_choice_and_its_source(cx: &mut TestAppContext) {
    let unattended = |harness: &Harness| {
        harness.engine.jobs.borrow()[0]
            .0
            .unattended
            .expect("a lane job always records the choice")
    };

    let plain = harness(&builds(1), graph(vec![leaf("a")]), &[]);
    let _started = start(&plain, start_request(), cx).await;
    assert_eq!(
        unattended(&plain),
        UnattendedChoice {
            value: true,
            source: UnattendedSource::Project
        }
    );
    assert_eq!(
        plain.engine.dispatcher_starts.borrow()[0].unattended,
        Some(UnattendedChoice {
            value: true,
            source: UnattendedSource::Project
        })
    );

    let kind = harness(
        &format!("{}unattended = false\n", builds(1)),
        graph(vec![leaf("a")]),
        &[],
    );
    let _started = start(&kind, start_request(), cx).await;
    assert_eq!(
        unattended(&kind),
        UnattendedChoice {
            value: false,
            source: UnattendedSource::Lane
        }
    );

    let chosen = harness(&builds(1), graph(vec![leaf("a")]), &[]);
    let request = StartLanes {
        unattended: Some(false),
        ..start_request()
    };
    let _started = start(&chosen, request, cx).await;
    assert_eq!(
        unattended(&chosen),
        UnattendedChoice {
            value: false,
            source: UnattendedSource::Start
        }
    );
}

// The project default comes from the seam the app fills, for the lane's job and the dispatcher.
#[gpui::test]
async fn a_job_takes_the_unattended_project_default_from_the_seam(cx: &mut TestAppContext) {
    let harness = harness(&builds(1), graph(vec![leaf("a")]), &[]);
    cx.update(|cx| bongos_workflow::ProjectUnattended::set(|_, _| false, cx));
    let _started = start(&harness, start_request(), cx).await;
    let off = Some(UnattendedChoice {
        value: false,
        source: UnattendedSource::Project,
    });
    assert_eq!(harness.engine.jobs.borrow()[0].0.unattended, off);
    assert_eq!(harness.engine.dispatcher_starts.borrow()[0].unattended, off);
}

// A task depending on an unfinished task is never picked; finishing it makes it the next pick.
#[gpui::test]
async fn a_task_waiting_on_an_unfinished_task_is_picked_once_it_finishes(cx: &mut TestAppContext) {
    let harness = harness(
        &builds(2),
        graph(vec![leaf("a"), after(leaf("b"), "a")]),
        &[],
    );
    let _started = start(&harness, start_request(), cx).await;

    assert_eq!(harness.engine.job_tasks(), ["a"]);
    let waiting = harness.lane("build", 2);
    assert_eq!(waiting.state, LaneState::Idle);
    assert!(
        matches!(&waiting.reason, Some(WaitReason::Dependency { on, .. }) if on.0 == "a"),
        "{:?}",
        waiting.reason
    );

    harness.update_graph(|tasks| finish(tasks, "a"));
    harness.set_run("a", RunStatus::Succeeded, cx);

    assert_eq!(harness.engine.job_tasks(), ["a", "b"]);
}

// The picker's reason of a pass is gone after a pass in which its lane returns before picking.
#[gpui::test]
async fn a_pick_reason_does_not_outlive_a_pass_that_skips_its_lane(cx: &mut TestAppContext) {
    let runs = crate::LaneRuns::default();
    cx.update(|cx| cx.set_global(runs.clone()));
    let harness = harness(
        &builds(2),
        graph(vec![leaf("a"), after(leaf("b"), "a")]),
        &[],
    );
    let started = start(&harness, start_request(), cx).await;
    let dispatcher = started.dispatcher.unwrap();
    assert!(runs.pick_reason("project-1", &TaskId::new("b")).is_some());
    assert_eq!(runs.pick_reason("other", &TaskId::new("b")), None);

    harness
        .writer
        .transact(|tx| {
            let mut lane = read_state_in(tx)?.lanes[&LaneId::new("build", 2)].clone();
            lane.state = LaneState::Paused;
            put_lane(tx, &lane)
        })
        .unwrap();
    cx.update(|cx| dispatcher.evaluate(true, cx));
    cx.run_until_parked();
    assert_eq!(runs.pick_reason("project-1", &TaskId::new("b")), None);
}

// A pass evaluates a lane again when the store moved between its snapshot and its transaction.
#[gpui::test]
async fn a_pass_restarts_when_the_store_moved(cx: &mut TestAppContext) {
    let harness = harness(&builds(1), graph(vec![leaf("a")]), &[]);
    harness.host.writes_on_graph.set(1);

    let started = start(&harness, start_request(), cx).await;

    let dispatcher = started.dispatcher.unwrap();
    assert_eq!(dispatcher.restarts(), 1);
    assert_eq!(harness.engine.job_tasks(), ["a"]);
    assert_eq!(harness.lane("build", 1).state, LaneState::Running);
}

// A refusal of the machine leaves the lane waiting, keeping its task, and nothing retries it
// until a timed pass.
#[gpui::test]
async fn an_environment_refusal_leaves_the_lane_waiting(cx: &mut TestAppContext) {
    let harness = harness(&builds(1), graph(vec![leaf("a")]), &[]);
    *harness.engine.refuse.borrow_mut() = Some(Refusal::new(
        RefusalKind::LowDiskSpace,
        "Only 1 GB is free.",
        "Free some space.",
    ));

    let started = start(&harness, start_request(), cx).await;

    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Waiting);
    assert_eq!(lane.job, None);
    assert_eq!(
        lane.reason,
        Some(WaitReason::Environment(
            "Only 1 GB is free. Free some space.".to_string()
        ))
    );
    assert_eq!(
        harness.state().owners[&TaskId::new("a")].state,
        OwnerState::Active
    );
    assert_eq!(harness.engine.job_tasks(), ["a"]);

    cx.update(|cx| started.dispatcher.as_ref().unwrap().pick_now(cx));
    cx.run_until_parked();
    assert_eq!(harness.engine.job_tasks(), ["a", "a"]);
    assert_eq!(harness.lane("build", 1).state, LaneState::Running);
}

// A project held back (restored, or its remote out of reach) leaves the lane waiting, not halted.
#[gpui::test]
async fn a_held_project_leaves_the_lane_waiting(cx: &mut TestAppContext) {
    let harness = harness(&builds(1), graph(vec![leaf("a")]), &[]);
    *harness.engine.refuse.borrow_mut() = Some(Refusal::new(
        RefusalKind::Held,
        "This project is being restored, so no workflow work starts in it.",
        "Try again when the restore is over.",
    ));

    let _started = start(&harness, start_request(), cx).await;

    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Waiting);
    assert!(matches!(lane.reason, Some(WaitReason::Environment(_))));
    assert_eq!(
        harness.state().owners[&TaskId::new("a")].state,
        OwnerState::Active
    );
}

// Any other refusal halts the lane and its task with the refusal's text.
#[gpui::test]
async fn another_refusal_halts_the_lane_and_its_task(cx: &mut TestAppContext) {
    let harness = harness(&builds(1), graph(vec![leaf("a")]), &[]);
    *harness.engine.refuse.borrow_mut() = Some(Refusal::new(
        RefusalKind::Invalid,
        "Workflow w is not valid.",
        "",
    ));

    let _started = start(&harness, start_request(), cx).await;

    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Halted);
    assert_eq!(lane.job, None);
    assert_eq!(
        lane.reason,
        Some(WaitReason::Failed("Workflow w is not valid.".to_string()))
    );
    let owner = harness.state().owners[&TaskId::new("a")].clone();
    assert_eq!(owner.state, OwnerState::Halted);
    assert_eq!(owner.reason.as_deref(), Some("Workflow w is not valid."));
}

// A lane on a runner whose own start of its task was refused for good halts with that refusal,
// rather than waiting forever for a worktree nobody makes.
#[gpui::test]
async fn a_runner_lane_whose_task_start_was_refused_for_good_halts_with_the_refusal(
    cx: &mut TestAppContext,
) {
    let table = "[[kind]]\nname = \"ci\"\nrunner = \"gh-1\"\n";
    let harness = harness(table, graph(vec![leaf("a")]), &[]);
    cx.update(|cx| scope(Some("gh-1"), Some("ci")).set(cx));
    *harness.engine.refuse.borrow_mut() = Some(Refusal::new(
        RefusalKind::NoTaskWorktree,
        "This task has no worktree.",
        "Start the task first (task: start).",
    ));
    let missing = bongos_work_engine::worktrees_engine::StartRefused {
        message: "origin of invoicing has no group branch g1".to_string(),
        reason: Some(bongos_workflow_model::FailureReason::GroupBranchMissing),
    };
    cx.update(|cx| {
        let starts = cx.default_global::<crate::dispatch_job::RunnerTaskStarts>();
        starts.begin("a");
        starts.finish("a", Some(&missing));
    });
    let request = StartLanes {
        only_kind: Some("ci".to_string()),
        ..start_request()
    };

    let _started = start(&harness, request, cx).await;

    let lane = harness.lane("ci", 1);
    assert_eq!(lane.state, LaneState::Halted, "{:?}", lane.reason);
    let want = "the task could not be started on this runner: origin of invoicing has no group \
                branch g1";
    assert_eq!(lane.reason, Some(WaitReason::Failed(want.to_string())));
    let owner = harness.state().owners[&TaskId::new("a")].clone();
    assert_eq!(owner.state, OwnerState::Halted);
    assert_eq!(owner.reason.as_deref(), Some(want));
}

// A run's own state (loaded twice, a drain, its cost cap, no try or wait to act on) is the job's,
// not the machine's: the lane halts on it as on an I/O refusal.
#[test]
fn a_runtime_refusal_is_not_an_environment_refusal() {
    for kind in [
        RefusalKind::AlreadyLoaded,
        RefusalKind::Draining,
        RefusalKind::OverCap,
        RefusalKind::NoTry,
        RefusalKind::NotWaiting,
        RefusalKind::Io,
    ] {
        assert!(!crate::dispatcher::environment_refusal(kind), "{kind:?}");
    }
}

// A run waiting on the person keeps its lane running; a cancel pauses the lane and the owner
// keeps the task.
#[gpui::test]
async fn waiting_on_you_keeps_the_lane_and_a_cancel_pauses_it(cx: &mut TestAppContext) {
    let harness = harness(&builds(1), graph(vec![leaf("a")]), &[]);
    let _started = start(&harness, start_request(), cx).await;
    let run = harness.run_of("a");

    harness.set_run("a", RunStatus::WaitingOnYou, cx);
    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Running);
    assert_eq!(lane.job.as_ref().map(|job| job.run_id.clone()), Some(run));

    harness.set_run("a", RunStatus::Cancelled, cx);
    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Paused);
    assert_eq!(lane.job, None);
    assert_eq!(
        lane.reason,
        Some(WaitReason::Other("job cancelled".to_string()))
    );
    let owner = harness.state().owners[&TaskId::new("a")].clone();
    assert_eq!(owner.state, OwnerState::Active);
    assert_eq!(owner.lane, Some(LaneId::new("build", 1)));
    assert_eq!(harness.engine.job_tasks(), ["a"]);
}

pub(crate) fn history_of(harness: &Harness, task: &str) -> Vec<String> {
    harness
        .writer
        .read(|read| read.task(task))
        .unwrap()
        .unwrap()
        .history
        .into_iter()
        .map(|entry| entry.event)
        .collect()
}

// A rollout that says wait leaves the lane idle with its reason and picks nothing.
#[gpui::test]
async fn a_policy_that_waits_leaves_the_lane_idle_with_its_reason(cx: &mut TestAppContext) {
    let harness = harness_with(
        &builds(1),
        graph(vec![leaf("a")]),
        &[],
        Rc::new(FixedPolicy(JobCommit::Wait("rolling out".to_string()))),
    );
    let _started = start(&harness, start_request(), cx).await;

    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Idle);
    assert_eq!(lane.job, None);
    assert_eq!(
        lane.reason,
        Some(WaitReason::Other("rolling out".to_string()))
    );
    assert!(harness.engine.job_tasks().is_empty());
    assert!(!harness.state().owners.contains_key(&TaskId::new("a")));
}

// A rollout that says stop first stops the lane at once, since it holds no job.
#[gpui::test]
async fn a_policy_that_stops_first_stops_the_idle_lane(cx: &mut TestAppContext) {
    let harness = harness_with(
        &builds(1),
        graph(vec![leaf("a")]),
        &[],
        Rc::new(FixedPolicy(JobCommit::StopFirst("rollout".to_string()))),
    );
    let _started = start(&harness, start_request(), cx).await;

    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Stopped);
    assert_eq!(lane.job, None);
    assert_eq!(lane.stop_requested, None);
    assert!(harness.engine.job_tasks().is_empty());
}

// A job whose preparation fails leaves the lane waiting with that reason and starts no run.
#[gpui::test]
async fn a_failed_preparation_leaves_the_lane_waiting(cx: &mut TestAppContext) {
    let harness = harness(&builds(1), graph(vec![leaf("a")]), &[]);
    *harness.host.setup_error.borrow_mut() = Some(WaitReason::Other("no tree".to_string()));

    let _started = start(&harness, start_request(), cx).await;

    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Waiting);
    assert_eq!(lane.job, None);
    assert_eq!(lane.reason, Some(WaitReason::Other("no tree".to_string())));
    assert!(harness.engine.job_tasks().is_empty());
    assert_eq!(
        harness.state().owners[&TaskId::new("a")].state,
        OwnerState::Active
    );
}

// With nothing in the graph an idle lane says nothing is ready.
#[gpui::test]
async fn an_empty_graph_leaves_the_lane_idle_with_nothing_ready(cx: &mut TestAppContext) {
    let harness = harness(&builds(1), graph(vec![]), &[]);
    let _started = start(&harness, start_request(), cx).await;

    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Idle);
    assert_eq!(
        lane.reason,
        Some(WaitReason::Other(NOTHING_READY.to_string()))
    );
}

// A workflow that halts halts its lane and its task.
#[gpui::test]
async fn a_halted_run_halts_its_lane_and_task(cx: &mut TestAppContext) {
    let harness = harness(&builds(1), graph(vec![leaf("a")]), &[]);
    let _started = start(&harness, start_request(), cx).await;
    let run = harness.run_of("a");

    harness.set_run("a", RunStatus::Halted, cx);

    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Halted);
    assert_eq!(
        lane.reason,
        Some(WaitReason::Failed(format!(
            "run {} halted",
            bongos_lanes_model::short_run(&run)
        )))
    );
    assert_eq!(
        harness.state().owners[&TaskId::new("a")].state,
        OwnerState::Halted
    );
}

// A second end for a run whose end was applied changes nothing, and a success counts once.
#[gpui::test]
async fn a_repeated_end_changes_nothing(cx: &mut TestAppContext) {
    let harness = harness(&builds(2), graph(vec![leaf("a"), leaf("c")]), &[]);
    let _started = start(&harness, start_request(), cx).await;
    let run_a = harness.run_of("a");
    let run_c = harness.run_of("c");

    cx.update(|cx| harness.engine.set(&run_a, RunStatus::Failed, cx));
    cx.run_until_parked();
    let halted = harness.state();
    let events = history_of(&harness, "a");
    assert_eq!(events.len(), 1);

    cx.update(|cx| harness.engine.set(&run_a, RunStatus::Halted, cx));
    cx.run_until_parked();
    cx.update(|cx| harness.engine.set(&run_a, RunStatus::Succeeded, cx));
    cx.run_until_parked();
    assert_eq!(harness.state(), halted);
    assert_eq!(history_of(&harness, "a"), events);

    harness.update_graph(|tasks| finish(tasks, "c"));
    cx.update(|cx| harness.engine.set(&run_c, RunStatus::Succeeded, cx));
    cx.run_until_parked();
    assert_eq!(harness.lane("build", 2).jobs_done, 1);
    let ended = harness.state();

    cx.update(|cx| harness.engine.set(&run_c, RunStatus::Succeeded, cx));
    cx.run_until_parked();
    cx.update(|cx| harness.engine.set(&run_c, RunStatus::Failed, cx));
    cx.run_until_parked();
    assert_eq!(harness.state(), ended);
    assert_eq!(harness.lane("build", 2).jobs_done, 1);
}

// A task-less job failing halts its lane and leaves an unrelated owner on that lane alone.
#[gpui::test]
async fn a_failed_job_with_no_task_leaves_an_unrelated_owner_alone(cx: &mut TestAppContext) {
    let harness = harness(&builds(1), graph(vec![]), &[]);
    let _started = start(&harness, start_request(), cx).await;
    let lane_id = LaneId::new("build", 1);
    let owner = OwnerRecord {
        lane: Some(lane_id),
        state: OwnerState::Ahead,
        since: SINCE.to_string(),
        by: Author::System,
        reason: None,
        prepared_commit: None,
        refreshed: false,
    };
    let mut lane = harness.lane("build", 1);
    harness
        .writer
        .transact(|tx| {
            lane.state = LaneState::Running;
            lane.job = Some(JobRecord {
                run_id: "0190extension".to_string(),
                subject: RunSubject::Other("project-1".to_string()),
                workflow: "w".to_string(),
                started: SINCE.to_string(),
                definition_commit: None,
                extension: None,
            });
            put_lane(tx, &lane)?;
            put_owner(tx, &TaskId::new("z"), &owner)
        })
        .unwrap();

    cx.update(|cx| harness.engine.set("0190extension", RunStatus::Failed, cx));
    cx.run_until_parked();

    assert_eq!(harness.lane("build", 1).state, LaneState::Halted);
    assert_eq!(harness.state().owners[&TaskId::new("z")], owner);
}

// A cancel of a failed job, whose lane is halted and still holds it, pauses the lane and clears
// the job; the owner keeps the task.
#[gpui::test]
async fn a_cancel_after_a_failure_pauses_the_halted_lane(cx: &mut TestAppContext) {
    let harness = harness(&builds(1), graph(vec![leaf("a")]), &[]);
    let _started = start(&harness, start_request(), cx).await;

    harness.set_run("a", RunStatus::Failed, cx);
    assert_eq!(harness.lane("build", 1).state, LaneState::Halted);

    harness.set_run("a", RunStatus::Cancelled, cx);
    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Paused);
    assert_eq!(lane.job, None);
    assert_eq!(
        lane.reason,
        Some(WaitReason::Other("job cancelled".to_string()))
    );
    let owner = harness.state().owners[&TaskId::new("a")].clone();
    assert_eq!(owner.lane, Some(LaneId::new("build", 1)));
}

// A second failure of a run whose failure halted its lane changes nothing.
#[gpui::test]
async fn a_duplicate_failure_of_a_halted_lane_changes_nothing(cx: &mut TestAppContext) {
    let harness = harness(&builds(1), graph(vec![leaf("a")]), &[]);
    let _started = start(&harness, start_request(), cx).await;

    harness.set_run("a", RunStatus::Failed, cx);
    let halted = harness.state();
    let events = history_of(&harness, "a");

    harness.set_run("a", RunStatus::Failed, cx);
    assert_eq!(harness.state(), halted);
    assert_eq!(history_of(&harness, "a"), events);
}

// A task-less job that fails halts its lane; a retry resumes it and its success leaves it idle.
#[gpui::test]
async fn a_task_less_job_resumes_on_retry_and_ends(cx: &mut TestAppContext) {
    let harness = harness(&builds(1), graph(vec![]), &[]);
    let _started = start(&harness, start_request(), cx).await;
    let mut lane = harness.lane("build", 1);
    let done_before = lane.jobs_done;
    harness
        .writer
        .transact(|tx| {
            lane.state = LaneState::Running;
            lane.job = Some(JobRecord {
                run_id: "0190extension".to_string(),
                subject: RunSubject::Other("project-1".to_string()),
                workflow: "w".to_string(),
                started: SINCE.to_string(),
                definition_commit: None,
                extension: None,
            });
            put_lane(tx, &lane)
        })
        .unwrap();

    cx.update(|cx| harness.engine.set("0190extension", RunStatus::Failed, cx));
    cx.run_until_parked();
    assert_eq!(harness.lane("build", 1).state, LaneState::Halted);

    cx.update(|cx| harness.engine.set("0190extension", RunStatus::Running, cx));
    cx.run_until_parked();
    let resumed = harness.lane("build", 1);
    assert_eq!(resumed.state, LaneState::Running);
    assert_eq!(resumed.reason, None);

    cx.update(|cx| {
        harness
            .engine
            .set("0190extension", RunStatus::Succeeded, cx)
    });
    cx.run_until_parked();
    let ended = harness.lane("build", 1);
    assert_eq!(ended.state, LaneState::Idle);
    assert_eq!(ended.job, None);
    assert_eq!(ended.jobs_done, done_before + 1);
    assert!(harness.state().owners.is_empty());
}

// A start whose lane lost its job while the job was prepared starts no run.
#[gpui::test]
async fn a_start_is_skipped_when_the_lane_no_longer_holds_the_run(cx: &mut TestAppContext) {
    let harness = harness(&builds(1), graph(vec![leaf("a")]), &[]);
    harness.host.gated.set(true);
    let _started = start(&harness, start_request(), cx).await;
    assert_eq!(harness.lane("build", 1).state, LaneState::Running);

    let mut lane = harness.lane("build", 1);
    harness
        .writer
        .transact(|tx| {
            lane.state = LaneState::Idle;
            lane.job = None;
            put_lane(tx, &lane)
        })
        .unwrap();
    harness.host.release();
    cx.run_until_parked();

    assert!(harness.engine.job_tasks().is_empty());
}

#[path = "lane_control_tests.rs"]
mod lane_control_tests;

#[path = "adopt_tests.rs"]
pub(crate) mod adopt_tests;

#[path = "counts_tests.rs"]
pub(crate) mod counts_tests;
#[path = "job_hooks_tests.rs"]
mod job_hooks_tests;

#[path = "pick_extension_tests.rs"]
mod pick_extension_tests;

#[path = "definition_policy_tests.rs"]
mod definition_policy_tests;

#[path = "lane_waits_tests.rs"]
mod lane_waits_tests;

#[path = "recovery_tests.rs"]
mod recovery_tests;

#[path = "work_ahead_dispatch_tests.rs"]
mod work_ahead_dispatch_tests;

// A fresh home has no project profile and a project has no lane table: the implicit table gives
// exactly one lane.
#[test]
fn a_fresh_home_with_no_profile_and_no_lane_table_runs_exactly_one_lane() {
    let table = LaneTable::implicit();
    let lanes =
        crate::locations::table_lane_ids(&table, "project-1", None, &crate::EngineScope::default());
    assert_eq!(lanes, [LaneId::new("default", 1)]);
}

// A project with no lanes running is in window mode: no engine host process, nothing started, no
// lane record, until a start is asked for.
#[gpui::test]
async fn a_project_with_no_lanes_running_is_in_window_mode_with_no_host_process(
    cx: &mut TestAppContext,
) {
    let harness = harness("", graph(vec![leaf("a")]), &[]);
    cx.run_until_parked();
    assert!(!cx.update(|cx| bongos_engine_host::EngineHostProcess::is_running(cx)));
    assert!(harness.engine.dispatcher_starts.borrow().is_empty());
    assert!(harness.engine.jobs.borrow().is_empty());
    assert!(harness.state().lanes.is_empty());
}

// A refused start says each problem with its hint, so a person at a terminal knows what to do.
#[test]
fn a_refusal_of_the_profile_says_the_problem_and_its_hint() {
    let refusal = crate::dispatcher::StartRefusal::Profile(vec![
        Problem {
            requirement: "drive:fast".to_string(),
            message: "drive 'fast' is not mounted".to_string(),
            hint: Some("mount the drive, then retry".to_string()),
        },
        Problem {
            requirement: "link:workspace".to_string(),
            message: "link workspace is missing".to_string(),
            hint: None,
        },
    ]);
    assert_eq!(
        refusal.to_string(),
        "the project profile refused the dispatcher: drive 'fast' is not mounted; mount the \
         drive, then retry; link workspace is missing"
    );
}

// Hosted kinds: a kind with `runner` runs only on the engine that has the label.
fn hosted_table() -> LaneTable {
    parse(
        "schema = 1\n[[kind]]\nname = \"build\"\ncount = 2\n[[kind]]\nname = \"ci\"\nrunner = \"gh-1\"\ncount = 3\n",
    )
    .unwrap()
}

fn scope(runner: Option<&str>, only_kind: Option<&str>) -> crate::EngineScope {
    crate::EngineScope {
        runner: runner.map(str::to_string),
        only_kind: only_kind.map(str::to_string),
    }
}

fn counts_for(scope: &crate::EngineScope) -> Vec<(String, u32)> {
    crate::dispatcher::effective_counts(&hosted_table(), "project-1", None, scope)
        .into_iter()
        .collect()
}

fn lane_ids_for(scope: &crate::EngineScope) -> Vec<String> {
    crate::locations::table_lane_ids(&hosted_table(), "project-1", None, scope)
        .iter()
        .map(ToString::to_string)
        .collect()
}

#[test]
fn a_machine_without_the_label_counts_zero_hosted_lanes() {
    for scope in [scope(None, None), scope(Some("gh-2"), None)] {
        assert_eq!(
            counts_for(&scope),
            [("build".to_string(), 2), ("ci".to_string(), 0)]
        );
        assert_eq!(lane_ids_for(&scope), ["build-1", "build-2"]);
    }
}

#[test]
fn the_engine_with_the_label_counts_one_hosted_lane() {
    let scope = scope(Some("gh-1"), None);
    assert_eq!(
        counts_for(&scope),
        [("build".to_string(), 2), ("ci".to_string(), 1)]
    );
    assert_eq!(lane_ids_for(&scope), ["build-1", "build-2", "ci-1"]);
}

#[test]
fn with_only_kind_that_kind_counts_one_and_every_other_kind_zero() {
    let scope = scope(Some("gh-1"), Some("ci"));
    assert_eq!(
        counts_for(&scope),
        [("build".to_string(), 0), ("ci".to_string(), 1)]
    );
    assert_eq!(lane_ids_for(&scope), ["ci-1"]);
    let plain = crate::EngineScope {
        runner: None,
        only_kind: Some("build".to_string()),
    };
    assert_eq!(lane_ids_for(&plain), ["build-1"]);
}

#[test]
fn only_kind_resolves_no_location_of_another_kind() {
    // build binds a directory; with only-kind ci only ci's locations are resolved.
    let table = parse(
        "schema = 1\n[[kind]]\nname = \"build\"\n[kind.binding]\ndirs = [\"out\"]\n[[kind]]\nname = \"ci\"\nrunner = \"gh-1\"\n",
    )
    .unwrap();
    let lanes = crate::locations::table_lane_ids(
        &table,
        "project-1",
        None,
        &scope(Some("gh-1"), Some("ci")),
    );
    assert_eq!(lanes, [LaneId::new("ci", 1)]);
    let inputs = crate::locations::LocationInputs {
        project_id: "project-1".to_string(),
        project_folder: "/w/project".into(),
        project_repository: None,
        home: "/home".into(),
        central: "/central".into(),
        repositories: Vec::new(),
    };
    let resolved = crate::locations::check_lanes(&inputs, &table, &lanes, None).unwrap();
    let kinds: Vec<&str> = resolved
        .iter()
        .map(|locations| locations.lane.kind.as_str())
        .collect();
    assert_eq!(kinds, ["ci"]);
}

#[gpui::test]
async fn a_start_with_only_kind_runs_that_kinds_one_lane_and_keeps_it_engine_wide(
    cx: &mut TestAppContext,
) {
    let table =
        "[[kind]]\nname = \"build\"\ncount = 2\n[[kind]]\nname = \"ci\"\nrunner = \"gh-1\"\n";
    let harness = harness(table, graph(vec![leaf("a")]), &[]);
    cx.update(|cx| scope(Some("gh-1"), None).set(cx));
    let request = StartLanes {
        only_kind: Some("ci".to_string()),
        ..start_request()
    };
    let _started = start(&harness, request, cx).await;
    let ids: Vec<String> = harness
        .state()
        .lanes
        .keys()
        .map(ToString::to_string)
        .collect();
    assert_eq!(ids, ["ci-1"]);
    let kept = cx.update(|cx| crate::EngineScope::current(cx));
    assert_eq!(kept, scope(Some("gh-1"), Some("ci")));
}

#[gpui::test]
async fn a_hosted_engine_without_only_kind_is_refused(cx: &mut TestAppContext) {
    let table =
        "[[kind]]\nname = \"build\"\ncount = 2\n[[kind]]\nname = \"ci\"\nrunner = \"gh-1\"\n";
    let harness = harness(table, graph(vec![leaf("a")]), &[]);
    cx.update(|cx| scope(Some("gh-1"), None).set(cx));
    let task = cx.update(|cx| harness.lanes.start(start_request(), cx));
    let error = task.await.err().expect("the start is refused");
    assert_eq!(
        error.downcast_ref::<crate::dispatcher::StartRefusal>(),
        Some(&crate::dispatcher::StartRefusal::HostedNeedsOnlyKind(
            "gh-1".to_string()
        ))
    );
    assert!(error.to_string().contains("only-kind"), "{error}");
    assert!(harness.state().lanes.is_empty());
}

#[gpui::test]
async fn a_machine_that_is_not_a_hosted_runner_starts_without_only_kind(cx: &mut TestAppContext) {
    let table =
        "[[kind]]\nname = \"build\"\ncount = 2\n[[kind]]\nname = \"ci\"\nrunner = \"gh-1\"\n";
    let harness = harness(table, graph(vec![leaf("a")]), &[]);
    cx.update(|cx| scope(None, None).set(cx));
    let _started = start(&harness, start_request(), cx).await;
    let ids: Vec<String> = harness
        .state()
        .lanes
        .keys()
        .map(ToString::to_string)
        .collect();
    assert_eq!(ids, ["build-1", "build-2"]);
}

#[gpui::test]
async fn an_unknown_only_kind_is_refused(cx: &mut TestAppContext) {
    let harness = harness(&builds(1), graph(vec![leaf("a")]), &[]);
    cx.update(|cx| scope(None, None).set(cx));
    let request = StartLanes {
        only_kind: Some("nope".to_string()),
        ..start_request()
    };
    let task = cx.update(|cx| harness.lanes.start(request, cx));
    let error = task.await.err().expect("the start is refused");
    assert_eq!(
        error.downcast_ref::<crate::dispatcher::StartRefusal>(),
        Some(&crate::dispatcher::StartRefusal::UnknownOnlyKind(
            "nope".to_string()
        ))
    );
}

/// The hold seam of the pick extensions: the tasks an extension holds join each pick's options,
/// read in the lane's transaction, and its refresh runs beside the passes without blocking them.
pub(crate) mod hold_seam_tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use bongos_project_repo::{StateRead, StateTx};
    use gpui::Task;

    use super::*;
    use crate::pick_extension::{ExtensionPick, Holds, PickExtension, PickExtensions};

    /// The namespace the test extension keeps the tasks it holds in.
    pub(crate) const HELD: &str = "test-holds";

    /// What a lane waiting on a task the test extension holds shows.
    pub(crate) fn fix_reason() -> WaitReason {
        WaitReason::Fix {
            fix: "fixes#3".to_string(),
            exhausted: false,
            note: None,
        }
    }

    /// A pick extension that holds the tasks the test set, and those named in [`HELD`] in the
    /// store, with [`fix_reason`]; it is not ready while `not_ready` is set.
    #[derive(Default)]
    pub(crate) struct HoldExtension {
        pub(crate) held: Mutex<BTreeSet<TaskId>>,
        pub(crate) not_ready: Mutex<Option<String>>,
        /// `before_pick` writes this task into [`HELD`] once.
        pub(crate) write_before: Mutex<Option<TaskId>>,
        /// Every refresh waits until the test answers it.
        pub(crate) gated: AtomicBool,
        pub(crate) gates: Mutex<Vec<oneshot::Sender<bool>>>,
        /// What an ungated refresh answers.
        pub(crate) changed: AtomicBool,
        pub(crate) refreshes: AtomicUsize,
    }

    impl HoldExtension {
        /// Answers every refresh in flight with `changed`.
        pub(crate) fn land(&self, changed: bool) {
            for gate in self.gates.lock().unwrap().drain(..) {
                gate.send(changed).ok();
            }
        }
    }

    impl PickExtension for HoldExtension {
        fn before_pick(&self, tx: &mut StateTx, _lane: &LaneId) -> ExtensionPick {
            if let Some(task) = self.write_before.lock().unwrap().take() {
                tx.kv(HELD)
                    .put(&task.0, toml::Value::Boolean(true))
                    .unwrap();
            }
            ExtensionPick::Pass
        }

        fn holds(&self, read: &StateRead, _project: &str, graph: &PickGraph) -> Holds {
            if let Some(why) = self.not_ready.lock().unwrap().clone() {
                return Holds::NotReady(why);
            }
            let mut held: BTreeMap<TaskId, WaitReason> = self
                .held
                .lock()
                .unwrap()
                .iter()
                .map(|task| (task.clone(), fix_reason()))
                .collect();
            for task in graph.walk() {
                if read.kv(HELD).get(&task.id.0).unwrap().is_some() {
                    held.insert(task.id.clone(), fix_reason());
                }
            }
            Holds::Ready(held)
        }

        fn refresh(&self, _project: &str, cx: &App) -> Task<bool> {
            self.refreshes.fetch_add(1, Ordering::SeqCst);
            if !self.gated.load(Ordering::SeqCst) {
                return Task::ready(self.changed.load(Ordering::SeqCst));
            }
            let (sender, receiver) = oneshot::channel();
            self.gates.lock().unwrap().push(sender);
            cx.background_executor()
                .spawn(async move { receiver.await.unwrap_or(false) })
        }
    }

    pub(crate) fn register(cx: &mut TestAppContext, extension: &Arc<HoldExtension>) {
        let extension = extension.clone();
        cx.update(|cx| PickExtensions::register(extension, cx));
    }

    fn pick_now(started: &LanesStarted, cx: &mut TestAppContext) {
        cx.update(|cx| started.dispatcher.as_ref().unwrap().pick_now(cx));
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn a_held_task_makes_a_lane_wait_with_the_hold_reason(cx: &mut TestAppContext) {
        let harness = harness(&builds(2), graph(vec![leaf("a"), leaf("b")]), &[]);
        let extension = Arc::new(HoldExtension::default());
        extension.held.lock().unwrap().insert(TaskId::new("a"));
        register(cx, &extension);

        let _started = start(&harness, start_request(), cx).await;

        assert_eq!(harness.engine.job_tasks(), ["b"]);
        let waiting = harness.lane("build", 2);
        assert_eq!(waiting.state, LaneState::Idle);
        assert!(waiting.job.is_none());
        assert_eq!(waiting.reason, Some(fix_reason()));
    }

    #[gpui::test]
    async fn a_hold_written_by_before_pick_is_seen_in_the_same_transaction(
        cx: &mut TestAppContext,
    ) {
        let harness = harness(&builds(1), graph(vec![leaf("a")]), &[]);
        let extension = Arc::new(HoldExtension::default());
        *extension.write_before.lock().unwrap() = Some(TaskId::new("a"));
        register(cx, &extension);

        let _started = start(&harness, start_request(), cx).await;

        assert!(harness.engine.job_tasks().is_empty());
        assert_eq!(harness.lane("build", 1).reason, Some(fix_reason()));
        let written = harness.writer.read(|read| read.kv(HELD).get("a")).unwrap();
        assert_eq!(written, Some(toml::Value::Boolean(true)));
    }

    // While the extension is not ready no lane picks, and a pass while its refresh is in flight
    // starts none; the refresh's landing passes again and the lanes pick.
    #[gpui::test]
    async fn a_not_ready_extension_keeps_every_lane_from_picking_until_its_refresh_lands(
        cx: &mut TestAppContext,
    ) {
        let harness = harness(&builds(2), graph(vec![leaf("a"), leaf("b")]), &[]);
        let extension = Arc::new(HoldExtension::default());
        *extension.not_ready.lock().unwrap() = Some("the fix queue is not read yet".to_string());
        extension.gated.store(true, Ordering::SeqCst);
        register(cx, &extension);

        let started = start(&harness, start_request(), cx).await;
        assert!(harness.engine.job_tasks().is_empty());
        assert_eq!(extension.refreshes.load(Ordering::SeqCst), 1);
        let passes = started.dispatcher.as_ref().unwrap().passes();
        pick_now(&started, cx);
        assert!(started.dispatcher.as_ref().unwrap().passes() > passes);
        assert_eq!(extension.refreshes.load(Ordering::SeqCst), 1);
        assert!(harness.engine.job_tasks().is_empty());
        for index in [1, 2] {
            assert_eq!(harness.lane("build", index).state, LaneState::Idle);
        }

        *extension.not_ready.lock().unwrap() = None;
        extension.land(true);
        cx.run_until_parked();

        let mut tasks = harness.engine.job_tasks();
        tasks.sort();
        assert_eq!(tasks, ["a", "b"]);
    }

    #[gpui::test]
    async fn a_not_ready_extension_leaves_something_to_take(cx: &mut TestAppContext) {
        let harness = harness(&builds(1), graph(Vec::new()), &[]);
        let extension = Arc::new(HoldExtension::default());
        *extension.not_ready.lock().unwrap() = Some("the fix queue is not read yet".to_string());
        register(cx, &extension);

        let started = start(&harness, start_request(), cx).await;
        let dispatcher = started.dispatcher.as_ref().unwrap();
        assert!(!cx.update(|cx| dispatcher.nothing_left_to_take(cx)));

        *extension.not_ready.lock().unwrap() = None;
        assert!(cx.update(|cx| dispatcher.nothing_left_to_take(cx)));
    }

    // A refresh that changed nothing adds no hold and clears its flag, so the next pass starts a
    // new one; with no hold the lanes pick as with no extension.
    #[gpui::test]
    async fn a_refresh_that_changed_nothing_clears_its_flag_and_adds_no_hold(
        cx: &mut TestAppContext,
    ) {
        let harness = harness(&builds(1), graph(vec![leaf("a")]), &[]);
        let extension = Arc::new(HoldExtension::default());
        register(cx, &extension);

        let started = start(&harness, start_request(), cx).await;
        assert_eq!(harness.engine.job_tasks(), ["a"]);
        let refreshes = extension.refreshes.load(Ordering::SeqCst);
        assert!(refreshes >= 1);

        pick_now(&started, cx);
        assert_eq!(extension.refreshes.load(Ordering::SeqCst), refreshes + 1);
    }

    // A gated refresh that lands clears its flag too, whatever it answers.
    #[gpui::test]
    async fn a_landed_refresh_lets_the_next_pass_start_another(cx: &mut TestAppContext) {
        let harness = harness(&builds(1), graph(vec![leaf("a")]), &[]);
        let extension = Arc::new(HoldExtension::default());
        extension.gated.store(true, Ordering::SeqCst);
        register(cx, &extension);

        let started = start(&harness, start_request(), cx).await;
        assert_eq!(extension.refreshes.load(Ordering::SeqCst), 1);
        extension.land(false);
        cx.run_until_parked();
        assert_eq!(extension.refreshes.load(Ordering::SeqCst), 1);

        pick_now(&started, cx);
        assert_eq!(extension.refreshes.load(Ordering::SeqCst), 2);
    }

    // No lane transaction waits on a refresh: one that never lands leaves the lanes picking.
    #[gpui::test]
    async fn a_refresh_that_never_lands_does_not_block_the_picks(cx: &mut TestAppContext) {
        let harness = harness(&builds(2), graph(vec![leaf("a"), leaf("b")]), &[]);
        let extension = Arc::new(HoldExtension::default());
        extension.gated.store(true, Ordering::SeqCst);
        extension.held.lock().unwrap().insert(TaskId::new("b"));
        register(cx, &extension);

        let _started = start(&harness, start_request(), cx).await;

        assert_eq!(harness.engine.job_tasks(), ["a"]);
        assert_eq!(harness.lane("build", 2).reason, Some(fix_reason()));
        assert_eq!(extension.gates.lock().unwrap().len(), 1);
    }
}

mod attempt_facts_tests {
    use bongos_pools_model::{AttemptFacts, DIAGNOSIS_ENGINE};
    use bongos_workflow_model::{Failure, FailureClass, FailureReason};

    use super::*;
    use crate::dispatcher::{attempt_facts, own_commit_count};

    #[test]
    fn a_failed_run_gives_its_reason_and_detail() {
        let failure = Failure::new(FailureReason::ProgramExitedNonzero, None, "exit 2");
        assert_eq!(
            attempt_facts(&failure, None),
            AttemptFacts {
                reason: FailureReason::ProgramExitedNonzero,
                detail: "exit 2".to_string(),
                declared: None,
                changed: None,
            }
        );
    }

    #[test]
    fn a_declared_diagnosis_gives_its_name() {
        let failure = Failure::declared(DIAGNOSIS_ENGINE, FailureClass::Task, None);
        let facts = attempt_facts(&failure, None);
        assert_eq!(facts.reason, FailureReason::ProgramDeclared);
        assert_eq!(facts.declared.as_deref(), Some(DIAGNOSIS_ENGINE));
    }

    #[test]
    fn a_run_with_and_without_its_own_commit() {
        let failure = Failure::new(FailureReason::NoProgress, None, "");
        for (said, changed) in [("2\n", Some(true)), ("0\n", Some(false)), ("", None)] {
            assert_eq!(
                attempt_facts(&failure, own_commit_count(said)).changed,
                changed,
                "{said:?}"
            );
        }
        assert_eq!(own_commit_count("not a count"), None);
    }

    #[test]
    fn an_unknown_run_has_no_facts() {
        let root = TempDir::new().unwrap();
        let engine = fake_engine(&writer(&root), &[]);
        assert_eq!(engine.run_attempt_facts("no-such-run"), None);
    }
}
