//! Group jobs in the dispatcher's picks and settles, over the fake host and engine of the
//! dispatcher tests and a fake group host; under a remote authority over the fake remote of the
//! remote claims tests.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use bongos_hosted_model::note::{EndClass, HostedNote};
use bongos_lanes_model::{
    AssignedWork, Assignment, GroupChild, GroupJob, GroupWait, GroupWaitReason, LaneId, LaneState,
    OwnerState, PickGraph, PickTask, RankKey, RunSubject, TaskId, TaskState, WaitReason,
};
use bongos_project_repo::{
    Fresh, LedgerAppend, RecordWrite, SharedState, StateError, StateTx, StateWriter, Swapped,
};
use bongos_project_repo_model::authority::{EngineId, RecordKey};
use bongos_work_engine::group_store::{GroupStore, group_record_key, parse_record, record_body};
use bongos_work_model::GroupBranch;
use bongos_work_model::groups::{
    GroupRecord, GroupRunId, Phase, ProjectGroupDefaults, UserGroupDefaults,
};
use bongos_workflow::{RunStatus, RunTree, StartSubject};
use gpui::{App, AppContext as _, Task, TestAppContext};

use super::{
    FALLBACK_DEFAULTS, GroupBacking, GroupDecl, GroupJobs, GroupJobsHost, JOBS_NAMESPACE,
    LAND_GROUP_NODE, group_job_request, wait_line,
};
use crate::dispatcher::LanesStarted;
use crate::dispatcher_tests::{Harness, builds, harness_in, leaf, start, start_request};
use crate::group_facts::BranchRepository;
use crate::pick_extension::{ExtensionPick, PickExtension, PickExtensions};
use crate::remote_claims::{TaskClaim, release_held};
use crate::remote_claims_tests::{
    FakeRemote, claim_on, policy, remote_harness_for, request, task_claim,
};
use crate::test_support::InstantWaiter;

pub(crate) const GROUP: &str = "g";
pub(crate) const BRANCH: &str = "strip-picker";
pub(crate) const PROJECT: &str = "project-1";

/// The group host of the tests: the declarations, records and lanes of each project as the test
/// set them, and every `status = done` write.
#[derive(Default)]
pub(crate) struct TestGroups {
    pub(crate) groups: Mutex<BTreeMap<String, Vec<GroupDecl>>>,
    pub(crate) backings: Mutex<BTreeMap<String, GroupBacking>>,
    pub(crate) lanes: Mutex<BTreeMap<String, Arc<StateWriter>>>,
    /// Every group whose file was written done, with its design phase as the store held it then.
    done: Mutex<Vec<(TaskId, Option<Phase>)>>,
    /// The `status = done` write fails.
    lose_done: AtomicBool,
    /// The checkout of each repository by name (`None` the only one); none counts no group.
    pub(crate) repositories: Mutex<BTreeMap<Option<String>, PathBuf>>,
    /// The refresh interval; `None` is the default.
    pub(crate) interval: Mutex<Option<u64>>,
    /// Every fetch, by checkout, in order.
    pub(crate) fetches: Mutex<Vec<PathBuf>>,
    /// Every count, by checkout and branch, in order.
    pub(crate) counted: Mutex<Vec<(PathBuf, String)>>,
    /// What each count answers, by checkout and branch; 0 when unset.
    pub(crate) behind_counts: Mutex<BTreeMap<(PathBuf, String), u32>>,
    /// Every fetch fails.
    pub(crate) fail_fetch: AtomicBool,
    /// Every count fails.
    pub(crate) fail_count: AtomicBool,
    /// Every fetch never answers.
    pub(crate) hang_fetch: AtomicBool,
    /// Group branches are off (`task_groups.branches`).
    pub(crate) branches_off: AtomicBool,
    /// Every set of records the host was handed, in order.
    pub(crate) published: Mutex<Vec<BTreeMap<String, GroupRecord>>>,
}

impl TestGroups {
    pub(crate) fn set_groups(&self, project: &str, groups: Vec<GroupDecl>) {
        self.groups
            .lock()
            .unwrap()
            .insert(project.to_string(), groups);
    }

    fn update_group(&self, project: &str, f: impl FnOnce(&mut GroupDecl)) {
        let mut groups = self.groups.lock().unwrap();
        let decl = groups
            .get_mut(project)
            .and_then(|groups| groups.first_mut())
            .unwrap();
        f(decl);
    }

    fn done(&self) -> Vec<(TaskId, Option<Phase>)> {
        self.done.lock().unwrap().clone()
    }
}

impl GroupJobsHost for TestGroups {
    fn branches_on(&self, _cx: &App) -> bool {
        !self.branches_off.load(Ordering::SeqCst)
    }

    fn publish_records(&self, records: BTreeMap<String, GroupRecord>, _cx: &mut App) {
        self.published.lock().unwrap().push(records);
    }

    fn groups(&self, project: &str, _cx: &App) -> Vec<GroupDecl> {
        self.groups
            .lock()
            .unwrap()
            .get(project)
            .cloned()
            .unwrap_or_default()
    }

    fn user_defaults(&self, _cx: &App) -> UserGroupDefaults {
        FALLBACK_DEFAULTS
    }

    fn backing(&self, project: &str, _cx: &App) -> Option<GroupBacking> {
        self.backings.lock().unwrap().get(project).cloned()
    }

    fn lanes_writer(&self, project: &str, _cx: &App) -> Option<Arc<StateWriter>> {
        self.lanes.lock().unwrap().get(project).cloned()
    }

    fn run_active(&self, _run: &str, _cx: &App) -> bool {
        false
    }

    fn mark_done(&self, project: &str, group: &TaskId, _cx: &mut App) -> Task<Result<()>> {
        if self.lose_done.load(Ordering::SeqCst) {
            return Task::ready(Err(anyhow::anyhow!("the work store did not answer")));
        }
        let design = self.lanes_writer_for(project).map(|writer| {
            writer
                .read(|read| super::groups_record(read, &group.0))
                .unwrap()
                .design
        });
        self.done.lock().unwrap().push((group.clone(), design));
        if let Some(groups) = self.groups.lock().unwrap().get_mut(project) {
            for decl in groups.iter_mut().filter(|decl| decl.id == *group) {
                decl.done = true;
            }
        }
        Task::ready(Ok(()))
    }

    fn branch_repository(
        &self,
        _project: &str,
        name: Option<&str>,
        _cx: &App,
    ) -> Option<BranchRepository> {
        let path = self
            .repositories
            .lock()
            .unwrap()
            .get(&name.map(str::to_string))
            .cloned()?;
        Some(BranchRepository {
            path,
            default_ref: crate::group_facts::default_ref(Some("main")),
        })
    }

    fn refresh_interval_seconds(&self, _cx: &App) -> u64 {
        self.interval
            .lock()
            .unwrap()
            .unwrap_or(crate::group_facts::DEFAULT_REFRESH_INTERVAL_SECONDS)
    }

    fn fetch(&self, repository: &BranchRepository, cx: &App) -> Task<Result<()>> {
        self.fetches.lock().unwrap().push(repository.path.clone());
        if self.hang_fetch.load(Ordering::SeqCst) {
            return cx.background_spawn(futures::future::pending());
        }
        if self.fail_fetch.load(Ordering::SeqCst) {
            return Task::ready(Err(anyhow::anyhow!("the remote did not answer")));
        }
        Task::ready(Ok(()))
    }

    fn behind(&self, repository: &BranchRepository, branch: &str, _cx: &App) -> Task<Result<u32>> {
        let key = (repository.path.clone(), branch.to_string());
        self.counted.lock().unwrap().push(key.clone());
        if self.fail_count.load(Ordering::SeqCst) {
            return Task::ready(Err(anyhow::anyhow!("no such branch")));
        }
        let count = self
            .behind_counts
            .lock()
            .unwrap()
            .get(&key)
            .copied()
            .unwrap_or(0);
        Task::ready(Ok(count))
    }
}

impl TestGroups {
    fn lanes_writer_for(&self, project: &str) -> Option<Arc<StateWriter>> {
        self.lanes.lock().unwrap().get(project).cloned()
    }
}

/// A branch group declaration with a design workflow and a finish workflow.
pub(crate) fn decl(children: Vec<GroupChild>) -> GroupDecl {
    GroupDecl {
        id: TaskId::new(GROUP),
        branch: GroupBranch {
            name: BRANCH.to_string(),
            repository: None,
            landing: None,
            landing_retries: None,
            update_when_behind: None,
            design_workflow: Some("design".to_string()),
            finish_workflow: Some("finish".to_string()),
            extra: Default::default(),
        },
        project: ProjectGroupDefaults::default(),
        children,
        done: false,
    }
}

pub(crate) fn child(id: &str, finished: bool) -> GroupChild {
    GroupChild {
        id: TaskId::new(id),
        finished,
        landed_at: None,
    }
}

/// The graph of a project whose only top-level task is the group with `children` (each done
/// when `done`).
pub(crate) fn group_graph(children: &[(&str, bool)]) -> PickGraph {
    let ids: Vec<&str> = children.iter().map(|(id, _)| *id).collect();
    let mut tasks = vec![PickTask::group(GROUP, &ids)];
    for (id, done) in children {
        let mut task = leaf(id);
        if *done {
            task.state = TaskState::Done;
            task.open_todo = None;
        }
        tasks.push(task);
    }
    PickGraph::new(vec![TaskId::new(GROUP)], tasks)
}

/// A local project `project` with `lanes` build lanes over `graph`, whose only repository is
/// checked out at `/repo`, and its group host entries.
pub(crate) fn local(
    groups: &Arc<TestGroups>,
    project: &str,
    graph: PickGraph,
    lanes: u32,
) -> Harness {
    let harness = harness_in(project, &builds(lanes), graph);
    *harness.host.repository.borrow_mut() = Some(PathBuf::from("/repo"));
    groups
        .lanes
        .lock()
        .unwrap()
        .insert(project.to_string(), harness.writer.clone());
    groups.backings.lock().unwrap().insert(
        project.to_string(),
        GroupBacking::Local(harness.writer.clone()),
    );
    harness
}

/// `local`, with the project's shared state on `remote` as engine `engine`.
fn remote(
    groups: &Arc<TestGroups>,
    remote: &Arc<FakeRemote>,
    project: &str,
    graph: PickGraph,
    engine: &str,
) -> Harness {
    let harness = remote_harness_for(
        remote,
        local(groups, project, graph, 1),
        EngineId::new(engine).unwrap(),
    );
    let store = GroupStore::remote(remote.clone(), policy(), Arc::new(InstantWaiter::default()));
    groups.backings.lock().unwrap().insert(
        project.to_string(),
        GroupBacking::Remote {
            store: Arc::new(store),
            state: remote.clone(),
        },
    );
    harness
}

pub(crate) fn register(groups: &Arc<TestGroups>, cx: &mut TestAppContext) -> GroupJobs {
    let jobs = GroupJobs::new(groups.clone());
    let registered = jobs.clone();
    cx.update(|cx| PickExtensions::register_last(Arc::new(registered), cx));
    jobs
}

fn record(harness: &Harness) -> GroupRecord {
    harness
        .writer
        .read(|read| super::groups_record(read, GROUP))
        .unwrap()
}

fn put_record(harness: &Harness, record: &GroupRecord) {
    harness
        .writer
        .transact(|tx| GroupStore::put_in(tx, GROUP, record))
        .unwrap();
}

fn remote_record(remote: &FakeRemote) -> GroupRecord {
    remote
        .body(&group_record_key(GROUP).unwrap())
        .map(|body| parse_record(&body).unwrap())
        .unwrap_or_default()
}

fn put_remote_record(remote: &FakeRemote, record: &GroupRecord) {
    remote.put(
        group_record_key(GROUP).unwrap(),
        record_body(record).unwrap(),
    );
}

fn running(run: &str) -> Phase {
    Phase::Running {
        run: GroupRunId(run.to_string()),
    }
}

fn failed(reason: &str, fix: Option<&str>) -> Phase {
    Phase::Failed {
        reason: reason.to_string(),
        fix: fix.map(str::to_string),
    }
}

pub(crate) fn pick_now(started: &LanesStarted, cx: &mut TestAppContext) {
    cx.update(|cx| started.dispatcher.as_ref().unwrap().pick_now(cx));
    cx.run_until_parked();
}

/// The workflow of each job start, in order.
pub(crate) fn started_workflows(harness: &Harness) -> Vec<String> {
    harness
        .engine
        .jobs
        .borrow()
        .iter()
        .map(|(request, _)| request.workflow.clone().unwrap_or_default())
        .collect()
}

pub(crate) fn job_entries(harness: &Harness) -> usize {
    harness
        .writer
        .read(|read| read.kv(JOBS_NAMESPACE).scan(""))
        .unwrap()
        .len()
}

// A design job runs in a fresh run tree cut from the remote group branch (the start request
// `group_job_request` builds), and its end records the children its graph edits created.
#[gpui::test]
async fn a_design_job_runs_in_a_fresh_tree_at_the_group_head_and_records_its_created_count(
    cx: &mut TestAppContext,
) {
    let groups = Arc::new(TestGroups::default());
    groups.set_groups(PROJECT, vec![decl(Vec::new())]);
    let harness = local(&groups, PROJECT, group_graph(&[]), 1);
    register(&groups, cx);

    let _started = start(&harness, start_request(), cx).await;

    let run = harness.run_of(GROUP);
    {
        let jobs = harness.engine.jobs.borrow();
        assert_eq!(jobs.len(), 1);
        let (request, seen) = &jobs[0];
        let expected = group_job_request(
            &TaskId::new(GROUP),
            "design",
            PathBuf::from("/repo"),
            BRANCH,
        );
        assert_eq!(request.subject, expected.subject);
        assert_eq!(
            request.subject,
            StartSubject::Task {
                id: GROUP.to_string(),
                todo_index: None,
            }
        );
        assert_eq!(request.workflow, expected.workflow);
        assert_eq!(request.tree, expected.tree);
        assert_eq!(
            request.tree,
            RunTree::Fresh {
                repo: Some(PathBuf::from("/repo")),
                base: Some(BRANCH.to_string()),
                merge_into: None,
            }
        );
        // The phase and the job were committed together, before the run was asked for.
        let job = seen.lanes[&LaneId::new("build", 1)].job.clone().unwrap();
        assert_eq!(job.run_id, run);
        assert_eq!(job.subject, RunSubject::Task(TaskId::new(GROUP)));
    }
    assert_eq!(record(&harness).design, running(&run));

    harness.engine.created.borrow_mut().insert(run, 3);
    harness.set_run(GROUP, RunStatus::Succeeded, cx);

    assert_eq!(record(&harness).design, Phase::Done { created: 3 });
    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Idle);
    assert!(lane.job.is_none());
    assert_eq!(job_entries(&harness), 0);
    assert!(groups.done().is_empty(), "a design that created steps");
    assert_eq!(started_workflows(&harness), ["design"]);
}

// A design that created nothing records `Done { created: 0 }` in its end's transaction, and then
// the group's file is written done.
#[gpui::test]
async fn an_empty_design_records_done_with_none_created_then_writes_the_group_done(
    cx: &mut TestAppContext,
) {
    let groups = Arc::new(TestGroups::default());
    groups.set_groups(PROJECT, vec![decl(Vec::new())]);
    let harness = local(&groups, PROJECT, group_graph(&[]), 1);
    register(&groups, cx);

    let _started = start(&harness, start_request(), cx).await;
    harness.set_run(GROUP, RunStatus::Succeeded, cx);

    assert_eq!(record(&harness).design, Phase::Done { created: 0 });
    assert_eq!(
        groups.done(),
        [(TaskId::new(GROUP), Some(Phase::Done { created: 0 }))],
        "written once the design's end committed"
    );
    assert_eq!(started_workflows(&harness), ["design"], "no finish runs");
}

// With the `status = done` write lost (a crash, a work store that did not answer), the next
// refresh finds the pair and writes it.
#[gpui::test]
async fn a_lost_done_write_is_written_by_the_next_refresh(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    groups.set_groups(PROJECT, vec![decl(Vec::new())]);
    let harness = local(&groups, PROJECT, group_graph(&[]), 1);
    register(&groups, cx);
    groups.lose_done.store(true, Ordering::SeqCst);

    let started = start(&harness, start_request(), cx).await;
    harness.set_run(GROUP, RunStatus::Succeeded, cx);
    assert!(groups.done().is_empty());
    assert_eq!(record(&harness).design, Phase::Done { created: 0 });

    groups.lose_done.store(false, Ordering::SeqCst);
    pick_now(&started, cx);

    assert_eq!(
        groups.done(),
        [(TaskId::new(GROUP), Some(Phase::Done { created: 0 }))]
    );
    // Once the file is done, no refresh writes it again.
    pick_now(&started, cx);
    assert_eq!(groups.done().len(), 1);
}

// A failed design is a stop: the lane halts with the failure, and the phase is `Failed` with no
// fix holding it yet.
#[gpui::test]
async fn a_failed_design_halts_the_owner(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    groups.set_groups(PROJECT, vec![decl(Vec::new())]);
    let harness = local(&groups, PROJECT, group_graph(&[]), 1);
    register(&groups, cx);

    let _started = start(&harness, start_request(), cx).await;
    let run = harness.run_of(GROUP);
    harness.set_run(GROUP, RunStatus::Failed, cx);

    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Halted);
    let Some(WaitReason::Failed(text)) = &lane.reason else {
        panic!("expected a failure, got {:?}", lane.reason);
    };
    assert!(text.contains("the design of group g failed"), "{text}");
    let Phase::Failed { reason, fix } = record(&harness).design else {
        panic!(
            "expected a failed design, got {:?}",
            record(&harness).design
        );
    };
    assert!(
        reason.contains(&bongos_lanes_model::short_run(&run)),
        "{reason}"
    );
    assert_eq!(fix, None);
    assert!(groups.done().is_empty());
}

// The finish is checked once more on fresh state right before its run starts: a child that
// opened since the pick refuses it, the run is never asked for and its phase is cleared.
#[gpui::test]
async fn the_recheck_refuses_a_finish_with_an_open_child(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    groups.set_groups(PROJECT, vec![decl(vec![child("c1", true)])]);
    let harness = local(&groups, PROJECT, group_graph(&[("c1", true)]), 1);
    let jobs = register(&groups, cx);
    harness.host.gated.set(true);

    let _started = start(&harness, start_request(), cx).await;
    let run = harness.run_of(GROUP);
    assert_eq!(record(&harness).finish, running(&run));

    groups.update_group(PROJECT, |decl| decl.children = vec![child("c1", false)]);
    harness.host.release();
    cx.run_until_parked();

    assert!(
        harness.engine.jobs.borrow().is_empty(),
        "no run was asked for"
    );
    assert_eq!(record(&harness).finish, Phase::NotRun);
    assert_eq!(job_entries(&harness), 0);
    let lane = harness.lane("build", 1);
    assert!(lane.job.is_none());
    let table = bongos_lanes_model::parse(&format!("schema = 1\n{}", builds(1))).unwrap();
    let lines = jobs.explain(PROJECT, &harness.state(), &table);
    assert!(
        lines.iter().any(|line| line.contains("c1 is open")),
        "{lines:?}"
    );
}

// With group branches off no group is declared: the lane's job is the picker's, nothing is
// published and the dry run has no group line.
#[gpui::test]
async fn nothing_runs_or_shows_while_group_branches_are_off(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    groups.set_groups(PROJECT, vec![decl(Vec::new())]);
    groups.branches_off.store(true, Ordering::SeqCst);
    let harness = local(&groups, PROJECT, group_graph(&[]), 1);
    let jobs = register(&groups, cx);

    let _started = start(&harness, start_request(), cx).await;

    assert_eq!(job_entries(&harness), 0);
    assert_eq!(record(&harness), GroupRecord::default());
    assert!(groups.published.lock().unwrap().is_empty());
    let table = bongos_lanes_model::parse(&format!("schema = 1\n{}", builds(1))).unwrap();
    assert!(jobs.explain(PROJECT, &harness.state(), &table).is_empty());
}

// The records of the groups go to the host, for the rows, when a refresh reads them.
#[gpui::test]
async fn the_records_read_by_a_refresh_are_published(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    groups.set_groups(PROJECT, vec![decl(Vec::new())]);
    let harness = local(&groups, PROJECT, group_graph(&[]), 1);
    register(&groups, cx);

    let _started = start(&harness, start_request(), cx).await;

    let run = harness.run_of(GROUP);
    let published = groups.published.lock().unwrap();
    let last = published.last().expect("the records were published");
    assert_eq!(last[GROUP].design, running(&run));
}

// The landing check reads running node names, so the constant must be the name the shipped ship PR
// workflow gives its landing node, not the program that node uses.
#[test]
fn the_landing_node_is_the_one_the_shipped_ship_pr_workflow_names() {
    let workflow: toml::Table = include_str!("../../bongos_workflow/shipped/ship-pr/workflow.toml")
        .parse()
        .unwrap();
    let node = workflow["nodes"][LAND_GROUP_NODE]
        .as_table()
        .expect("the workflow has a node with the landing node's name");
    assert_eq!(node["use"].as_str(), Some("land-group"));
}

// Each wait of a group job reads as a line that names the group and the job.
#[test]
fn each_group_wait_has_a_line_that_names_the_group_and_the_job() {
    let wait = |job, wait| wait_line(&TaskId::new("g"), job, &GroupWaitReason::Group(wait));
    let cases = [
        (
            GroupJob::Finish,
            GroupWait::ChildOpen {
                child: TaskId::new("c1"),
            },
            "group g finish: waits: c1 is not done",
        ),
        (
            GroupJob::Update,
            GroupWait::NotUpdated,
            "group g update: waits: the group branch has not been updated since the last landing",
        ),
        (
            GroupJob::Update,
            GroupWait::Landing,
            "group g update: waits: a leaf is landing",
        ),
        (
            GroupJob::Design,
            GroupWait::DesignDone,
            "group g design: design already done",
        ),
        (
            GroupJob::Finish,
            GroupWait::FinishStarted,
            "group g finish: finish already started",
        ),
        (
            GroupJob::Design,
            GroupWait::NoWorkflow,
            "group g design: no workflow declared for this job",
        ),
        (
            GroupJob::Design,
            GroupWait::NoDesignWorkflow,
            "group g design: waits: no design workflow declared and the group has no children",
        ),
    ];
    for (job, group_wait, line) in cases {
        assert_eq!(wait(job, group_wait), line);
    }
}

/// A pick extension that assigns a queue job with no task before the picker, every time.
struct QueuePull;

impl PickExtension for QueuePull {
    fn before_pick(&self, _tx: &mut StateTx, _lane: &LaneId) -> ExtensionPick {
        ExtensionPick::Assign(Assignment {
            work: AssignedWork::Extension {
                kind: "queue".to_string(),
                task: None,
                payload: Default::default(),
                tree: None,
            },
            workflow: "w".to_string(),
            inputs: Vec::new(),
            rank: RankKey { levels: Vec::new() },
            reason: "queue item".to_string(),
            owner_change: Vec::new(),
            refresh_first: false,
            refresh: None,
            run_id: None,
            unattended: None,
            exemptions: Vec::new(),
            work_ahead: None,
        })
    }
}

// The pools' queue pull keeps first claim on a free lane, even registered after the group jobs
// (pools register their extension only once `pools.enabled` turns on).
#[gpui::test]
async fn a_queue_pull_answering_first_wins_the_lane(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    groups.set_groups(PROJECT, vec![decl(Vec::new())]);
    let harness = local(&groups, PROJECT, group_graph(&[]), 1);
    register(&groups, cx);
    cx.update(|cx| PickExtensions::register(Arc::new(QueuePull), cx));

    let _started = start(&harness, start_request(), cx).await;

    assert_eq!(started_workflows(&harness), ["w"]);
    let job = harness.lane("build", 1).job.unwrap();
    assert_eq!(job.extension.as_deref(), Some("queue"));
    assert_eq!(record(&harness), GroupRecord::default());
    assert_eq!(job_entries(&harness), 0);
}

// With no branch group the project behaves as before: the picker's leaf runs and the group jobs
// write nothing.
#[gpui::test]
async fn a_project_with_no_branch_group_is_left_to_the_picker(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    let graph = PickGraph::new(vec![TaskId::new("a")], vec![leaf("a")]);
    let harness = local(&groups, PROJECT, graph, 1);
    register(&groups, cx);

    let _started = start(&harness, start_request(), cx).await;

    assert_eq!(harness.engine.job_tasks(), ["a"]);
    assert_eq!(job_entries(&harness), 0);
    assert_eq!(
        harness.state().owners[&TaskId::new("a")].state,
        OwnerState::Active
    );
}

// Under a remote authority two engines' lanes see the same design; the claim of the group's task
// admits one of them, which alone writes the started phase and runs it.
#[gpui::test]
async fn a_hosted_lane_claims_a_group_job_once(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    let shared = Arc::new(FakeRemote::default());
    groups.set_groups("project-1", vec![decl(Vec::new())]);
    groups.set_groups("project-2", vec![decl(Vec::new())]);
    let first = remote(&groups, &shared, "project-1", group_graph(&[]), "laptop");
    let second = remote(&groups, &shared, "project-2", group_graph(&[]), "desk");
    register(&groups, cx);
    // The first lane's claim wins while its start waits, so the second reads the design not run
    // yet and tries to claim it too.
    first.host.gated.set(true);

    let _first = start(&first, start_request(), cx).await;
    assert_eq!(remote_record(&shared), GroupRecord::default());
    let _second = start(&second, start_request(), cx).await;
    first.host.release();
    cx.run_until_parked();

    let runs: Vec<String> = [&first, &second]
        .iter()
        .flat_map(|harness| {
            harness
                .engine
                .jobs
                .borrow()
                .iter()
                .filter_map(|(request, _)| request.run_id.clone())
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(runs.len(), 1, "one design runs: {runs:?}");
    assert_eq!(remote_record(&shared).design, running(&runs[0]));
    let claim: TaskClaim =
        toml::from_str(&shared.body(&RecordKey::Task(GROUP.to_string())).unwrap()).unwrap();
    assert_eq!(claim.engine, Some(EngineId::new("laptop").unwrap()));
    assert!(second.lane("build", 1).job.is_none());
}

/// The group's task record as 99's give-back leaves a halted job held by fix `item`.
fn held_claim(item: &str) -> String {
    let claim = TaskClaim {
        state: Some(OwnerState::Halted),
        note: Some(HostedNote {
            attempts: 1,
            class: EndClass::Cancelled,
            tree: "t".to_string(),
            cancels: 0,
            held_by: Some(item.to_string()),
            ending: None,
            limit_ends: 0,
            usage_ends: 0,
            give_backs: 0,
        }),
        ..TaskClaim::default()
    };
    toml::to_string(&claim).unwrap()
}

fn due_finish() -> GroupDecl {
    decl(vec![child("c1", true)])
}

// A failed finish held by a fix item records the item and is no candidate; once `release_held`
// clears the hold the phase is released and the finish is taken again.
#[gpui::test]
async fn a_failed_finish_held_by_a_fix_is_taken_again_once_release_held_clears_it(
    cx: &mut TestAppContext,
) {
    let groups = Arc::new(TestGroups::default());
    let shared = Arc::new(FakeRemote::default());
    groups.set_groups(PROJECT, vec![due_finish()]);
    let harness = remote(
        &groups,
        &shared,
        PROJECT,
        group_graph(&[("c1", true)]),
        "laptop",
    );
    put_remote_record(
        &shared,
        &GroupRecord {
            finish: failed("checks failed", None),
            ..GroupRecord::default()
        },
    );
    shared.put(RecordKey::Task(GROUP.to_string()), held_claim("fixes#4"));
    register(&groups, cx);

    let started = start(&harness, start_request(), cx).await;

    assert_eq!(
        remote_record(&shared).finish,
        failed("checks failed", Some("fixes#4"))
    );
    assert!(harness.engine.jobs.borrow().is_empty());

    let released = release_held(
        shared.as_ref(),
        &TaskId::new(GROUP),
        "fixes#4",
        policy(),
        &InstantWaiter::default(),
    )
    .await
    .unwrap();
    assert!(released);
    pick_now(&started, cx);

    assert_eq!(started_workflows(&harness), ["finish"]);
    let run = harness.run_of(GROUP);
    assert_eq!(remote_record(&shared).finish, running(&run));
}

// A failed finish whose give-back has not filed its stop yet (no fix holds it) stays failed: a
// refresh never retakes it early.
#[gpui::test]
async fn a_failed_finish_with_no_fix_yet_is_not_retaken_by_refresh(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    let shared = Arc::new(FakeRemote::default());
    groups.set_groups(PROJECT, vec![due_finish()]);
    let harness = remote(
        &groups,
        &shared,
        PROJECT,
        group_graph(&[("c1", true)]),
        "laptop",
    );
    let failed_finish = GroupRecord {
        finish: failed("checks failed", None),
        ..GroupRecord::default()
    };
    put_remote_record(&shared, &failed_finish);
    register(&groups, cx);

    let started = start(&harness, start_request(), cx).await;
    pick_now(&started, cx);

    assert_eq!(remote_record(&shared), failed_finish);
    assert!(harness.engine.jobs.borrow().is_empty());
}

// A `Running` phase that no lane job and no run names (a crash between the phase and the start)
// is cleared by the refresh, and the design is a candidate again.
#[gpui::test]
async fn a_running_phase_with_no_live_job_or_run_is_cleared_by_refresh(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    groups.set_groups(PROJECT, vec![decl(Vec::new())]);
    let harness = local(&groups, PROJECT, group_graph(&[]), 1);
    put_record(
        &harness,
        &GroupRecord {
            design: running("0190gone"),
            ..GroupRecord::default()
        },
    );
    register(&groups, cx);

    let started = start(&harness, start_request(), cx).await;
    pick_now(&started, cx);

    let run = harness.run_of(GROUP);
    assert_ne!(run, "0190gone");
    assert_eq!(record(&harness).design, running(&run));
    assert_eq!(started_workflows(&harness), ["design"]);
}

// Under a remote authority, too, a `Running` phase that no claim names is cleared by the refresh.
#[gpui::test]
async fn a_remote_running_phase_with_no_claim_is_cleared_by_refresh(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    let shared = Arc::new(FakeRemote::default());
    groups.set_groups(PROJECT, vec![decl(Vec::new())]);
    let harness = remote(&groups, &shared, PROJECT, group_graph(&[]), "laptop");
    put_remote_record(
        &shared,
        &GroupRecord {
            design: running("0190gone"),
            ..GroupRecord::default()
        },
    );
    register(&groups, cx);

    let started = start(&harness, start_request(), cx).await;
    pick_now(&started, cx);

    let run = harness.run_of(GROUP);
    assert_ne!(run, "0190gone");
    assert_eq!(remote_record(&shared).design, running(&run));
}

// A phase write that fails fails the pick's transaction: the job's entry written before it is
// rolled back with it, and no run is asked for.
#[gpui::test]
async fn a_failed_phase_write_fails_the_pick_and_rolls_back_its_entry(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    groups.set_groups(PROJECT, vec![decl(Vec::new())]);
    let harness = local(&groups, PROJECT, group_graph(&[]), 1);
    let jobs = register(&groups, cx);
    jobs.lock().fail_phase_writes = true;

    let _started = start(&harness, start_request(), cx).await;

    assert!(harness.engine.jobs.borrow().is_empty());
    assert_eq!(job_entries(&harness), 0, "the entry is rolled back");
    assert_eq!(record(&harness), GroupRecord::default());
    assert!(harness.lane("build", 1).job.is_none());
}

/// The group's task record on `remote`, `None` when no lane holds it.
fn claim_lane(remote: &FakeRemote) -> Option<LaneId> {
    remote
        .body(&RecordKey::Task(GROUP.to_string()))
        .and_then(|body| toml::from_str::<TaskClaim>(&body).ok())
        .and_then(|claim| claim.lane)
}

// Under a remote authority a design's end is owed to the remote: the refresh its end starts
// writes it, then the entry is dropped and the group's claim released.
#[gpui::test]
async fn a_remote_design_end_lands_on_the_remote_and_then_the_claim_goes(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    let shared = Arc::new(FakeRemote::default());
    groups.set_groups(PROJECT, vec![decl(Vec::new())]);
    let harness = remote(&groups, &shared, PROJECT, group_graph(&[]), "laptop");
    register(&groups, cx);

    let _started = start(&harness, start_request(), cx).await;
    let run = harness.run_of(GROUP);
    assert_eq!(remote_record(&shared).design, running(&run));
    assert!(claim_lane(&shared).is_some());

    harness.engine.created.borrow_mut().insert(run, 2);
    harness.set_run(GROUP, RunStatus::Succeeded, cx);

    assert_eq!(remote_record(&shared).design, Phase::Done { created: 2 });
    assert_eq!(
        record(&harness),
        GroupRecord::default(),
        "nothing written locally"
    );
    assert_eq!(job_entries(&harness), 0);
    assert_eq!(claim_lane(&shared), None);
    assert_eq!(started_workflows(&harness), ["design"]);
}

// A failed remote finish lands as `Failed` with no fix, and the lane halts.
#[gpui::test]
async fn a_remote_finish_failure_lands_as_failed_with_no_fix(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    let shared = Arc::new(FakeRemote::default());
    groups.set_groups(PROJECT, vec![due_finish()]);
    let harness = remote(
        &groups,
        &shared,
        PROJECT,
        group_graph(&[("c1", true)]),
        "laptop",
    );
    register(&groups, cx);

    let _started = start(&harness, start_request(), cx).await;
    let run = harness.run_of(GROUP);
    harness.set_run(GROUP, RunStatus::Failed, cx);

    let Phase::Failed { reason, fix } = remote_record(&shared).finish else {
        panic!(
            "expected a failed finish, got {:?}",
            remote_record(&shared).finish
        );
    };
    assert!(
        reason.contains(&bongos_lanes_model::short_run(&run)),
        "{reason}"
    );
    assert_eq!(fix, None);
    assert_eq!(harness.lane("build", 1).state, LaneState::Halted);
    assert_eq!(started_workflows(&harness), ["finish"]);
}

/// A shared state whose swaps fail while `down` is set, as a remote that cannot be reached.
struct Flaky {
    inner: Arc<FakeRemote>,
    down: AtomicBool,
}

impl SharedState for Flaky {
    fn read_fresh(&self, keys: &[RecordKey]) -> Task<Result<Fresh>> {
        self.inner.read_fresh(keys)
    }

    fn swap(&self, writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>> {
        if self.down.load(Ordering::SeqCst) {
            return Task::ready(Err(StateError::RemoteUnreachable(
                "the remote did not answer".to_string(),
            )));
        }
        self.inner.swap(writes)
    }

    fn append(&self, append: LedgerAppend) -> Task<Result<(), StateError>> {
        self.inner.append(append)
    }
}

/// Makes `project` write its group records to `shared` through a remote that can go down; its
/// claims still go to `shared` itself.
fn flaky_records(groups: &TestGroups, shared: &Arc<FakeRemote>, project: &str) -> Arc<Flaky> {
    let flaky = Arc::new(Flaky {
        inner: shared.clone(),
        down: AtomicBool::new(false),
    });
    groups.backings.lock().unwrap().insert(
        project.to_string(),
        GroupBacking::Remote {
            store: Arc::new(GroupStore::remote(
                flaky.clone(),
                policy(),
                Arc::new(InstantWaiter::default()),
            )),
            state: shared.clone(),
        },
    );
    flaky
}

// While a remote design's end is owed (its write did not land yet), the engine keeps the
// group's claim, so another engine's refresh, with its own group jobs, does not take the
// `Running` phase for one no claim names and clear it; once the write lands the claim goes.
#[gpui::test]
async fn an_owed_remote_end_keeps_the_claim_so_no_other_engine_clears_the_phase(
    cx: &mut TestAppContext,
) {
    let shared = Arc::new(FakeRemote::default());
    let laptop_groups = Arc::new(TestGroups::default());
    let desk_groups = Arc::new(TestGroups::default());
    laptop_groups.set_groups("project-1", vec![decl(Vec::new())]);
    desk_groups.set_groups("project-2", vec![decl(Vec::new())]);
    let laptop = remote(
        &laptop_groups,
        &shared,
        "project-1",
        group_graph(&[]),
        "laptop",
    );
    let flaky = flaky_records(&laptop_groups, &shared, "project-1");
    let desk = remote(&desk_groups, &shared, "project-2", group_graph(&[]), "desk");
    register(&laptop_groups, cx);
    register(&desk_groups, cx);

    let laptop_started = start(&laptop, start_request(), cx).await;
    let run = laptop.run_of(GROUP);
    assert_eq!(remote_record(&shared).design, running(&run));

    flaky.down.store(true, Ordering::SeqCst);
    laptop.engine.created.borrow_mut().insert(run.clone(), 2);
    laptop.set_run(GROUP, RunStatus::Succeeded, cx);
    pick_now(&laptop_started, cx);

    // The end is kept in the lanes' store and the claim is kept with it; the lane, with no
    // restart, rests idle.
    assert!(laptop.lane("build", 1).job.is_none());
    assert_eq!(laptop.lane("build", 1).state, LaneState::Idle);
    assert_eq!(job_entries(&laptop), 1);
    assert_eq!(remote_record(&shared).design, running(&run));
    assert_eq!(claim_lane(&shared), Some(LaneId::new("build", 1)));

    let desk_started = start(&desk, start_request(), cx).await;
    pick_now(&desk_started, cx);
    assert_eq!(remote_record(&shared).design, running(&run), "not cleared");
    assert!(desk.engine.jobs.borrow().is_empty());

    flaky.down.store(false, Ordering::SeqCst);
    pick_now(&laptop_started, cx);

    assert_eq!(remote_record(&shared).design, Phase::Done { created: 2 });
    assert_eq!(job_entries(&laptop), 0);
    assert_eq!(claim_lane(&shared), None);
    pick_now(&desk_started, cx);
    assert!(desk.engine.jobs.borrow().is_empty(), "the design ran once");
    assert_eq!(started_workflows(&laptop), ["design"]);
}

// An engine that stopped while a remote design's end was owed starts again with the end in its
// store and its lane's claim on the group on the remote. The lane recovers the claim and adopts
// no owner for the group (which would make the group its own lane work), and claims nothing new
// while the end is owed, so its lane ref keeps naming the group; once the end lands the group's
// claim is released and the lane takes other work.
#[gpui::test]
async fn a_restart_with_an_owed_end_releases_the_group_once_the_end_lands(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    let shared = Arc::new(FakeRemote::default());
    groups.set_groups(PROJECT, vec![decl(Vec::new())]);
    let graph = PickGraph::new(
        vec![TaskId::new(GROUP), TaskId::new("a")],
        vec![PickTask::group(GROUP, &[]), leaf("a")],
    );
    let harness = remote(&groups, &shared, PROJECT, graph, "laptop");
    let flaky = flaky_records(&groups, &shared, PROJECT);
    flaky.down.store(true, Ordering::SeqCst);
    // As the stopped engine left it.
    let run = "0190owed";
    put_remote_record(
        &shared,
        &GroupRecord {
            design: running(run),
            ..GroupRecord::default()
        },
    );
    claim_on(&shared, &request(1, &[GROUP])).await;
    harness
        .writer
        .transact(|tx| {
            super::put_entry(
                tx,
                run,
                &super::JobEntry {
                    group: GROUP.to_string(),
                    job: "design".to_string(),
                    request: None,
                    remote: true,
                    ends: vec![super::PhaseWrite::Done { created: 1 }],
                },
            )
        })
        .unwrap();
    register(&groups, cx);

    let started = start(&harness, start_request(), cx).await;
    pick_now(&started, cx);

    let lane = LaneId::new("build", 1);
    assert!(
        !harness.state().owners.contains_key(&TaskId::new(GROUP)),
        "no owner is adopted for the group: {:?}",
        harness.state().owners
    );
    assert!(harness.engine.jobs.borrow().is_empty());
    assert_eq!(claim_lane(&shared), Some(lane.clone()));
    assert_eq!(task_claim(&shared, "a"), None, "nothing new is claimed");
    assert_eq!(remote_record(&shared).design, running(run));
    assert_eq!(job_entries(&harness), 1);

    flaky.down.store(false, Ordering::SeqCst);
    pick_now(&started, cx);

    assert_eq!(remote_record(&shared).design, Phase::Done { created: 1 });
    assert_eq!(job_entries(&harness), 0);
    assert_eq!(claim_lane(&shared), None, "the group is claimed no more");
    assert_eq!(harness.engine.job_tasks(), ["a"]);
    assert_eq!(task_claim(&shared, "a").unwrap().lane, Some(lane));
}

// An engine that stopped while its lane was halted on a failed group design starts again with
// the halted job on the lane and the lane's claim on the group on the remote. The lane recovers
// the claim as its group job's and adopts no owner for the group, so it stays halted on the job
// and claims nothing new.
#[gpui::test]
async fn a_restart_keeps_a_halted_group_job_on_its_lane(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    let shared = Arc::new(FakeRemote::default());
    groups.set_groups(PROJECT, vec![decl(Vec::new())]);
    let graph = PickGraph::new(
        vec![TaskId::new(GROUP), TaskId::new("a")],
        vec![PickTask::group(GROUP, &[]), leaf("a")],
    );
    let harness = remote(&groups, &shared, PROJECT, graph, "laptop");
    // As the stopped engine left it: the failure landed, the job stays its lane's.
    let run = "0190halt";
    put_remote_record(
        &shared,
        &GroupRecord {
            design: failed("run 0190halt halted", None),
            ..GroupRecord::default()
        },
    );
    claim_on(&shared, &request(1, &[GROUP])).await;
    put_design_entry(&harness, run, true);
    let lane = LaneId::new("build", 1);
    harness
        .writer
        .transact(|tx| {
            crate::store::put_lane(
                tx,
                &bongos_lanes_model::LaneRecord {
                    kind: "build".to_string(),
                    index: 1,
                    state: LaneState::Halted,
                    reason: Some(WaitReason::Failed(
                        "the design of group g halted".to_string(),
                    )),
                    job: Some(group_job(run)),
                    jobs_done: 0,
                    pause_requested: false,
                    stop_requested: None,
                    bound: None,
                    runs_on: Some("laptop".to_string()),
                },
            )
        })
        .unwrap();
    harness.engine.know(run, "design", RunStatus::Halted);
    register(&groups, cx);

    let started = start(&harness, start_request(), cx).await;
    pick_now(&started, cx);

    assert!(
        !harness.state().owners.contains_key(&TaskId::new(GROUP)),
        "no owner is adopted for the group: {:?}",
        harness.state().owners
    );
    let record = harness.lane("build", 1);
    assert_eq!(record.state, LaneState::Halted);
    assert_eq!(record.job.map(|job| job.run_id), Some(run.to_string()));
    assert_eq!(claim_lane(&shared), Some(lane));
    assert_eq!(task_claim(&shared, "a"), None, "nothing new is claimed");
    assert!(harness.engine.jobs.borrow().is_empty());
    assert_eq!(job_entries(&harness), 1, "the halted job keeps its entry");
}

/// A shared state that, at its first swap, deletes the group job entry of `run` from `lanes`
/// before the swap goes through: a job cleared while its started phase is in flight.
struct ClearsAtSwap {
    inner: Arc<FakeRemote>,
    lanes: Arc<StateWriter>,
    run: Mutex<Option<String>>,
}

impl SharedState for ClearsAtSwap {
    fn read_fresh(&self, keys: &[RecordKey]) -> Task<Result<Fresh>> {
        self.inner.read_fresh(keys)
    }

    fn swap(&self, writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>> {
        if let Some(run) = self.run.lock().unwrap().take() {
            self.lanes
                .transact(|tx| tx.kv(JOBS_NAMESPACE).delete(&run))
                .unwrap();
        }
        self.inner.swap(writes)
    }

    fn append(&self, append: LedgerAppend) -> Task<Result<(), StateError>> {
        self.inner.append(append)
    }
}

/// The lane job of group job `run` of group [`GROUP`].
fn group_job(run: &str) -> bongos_lanes_model::JobRecord {
    bongos_lanes_model::JobRecord {
        run_id: run.to_string(),
        subject: RunSubject::Task(TaskId::new(GROUP)),
        workflow: "design".to_string(),
        started: "2026-01-01T00:00:00Z".to_string(),
        definition_commit: None,
        extension: Some(bongos_lanes_model::GROUP_JOB_KIND.to_string()),
    }
}

/// Writes the entry of a design picked as `run`, under a remote authority when `remote`.
fn put_design_entry(harness: &Harness, run: &str, remote: bool) {
    harness
        .writer
        .transact(|tx| {
            super::put_entry(
                tx,
                run,
                &super::JobEntry {
                    group: GROUP.to_string(),
                    job: "design".to_string(),
                    request: None,
                    remote,
                    ends: Vec::new(),
                },
            )
        })
        .unwrap();
}

// A started phase that lands on the remote after its job was cleared is cleared again at once,
// and the start is refused.
#[gpui::test]
async fn a_start_landing_after_its_job_was_cleared_is_cleared_again(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    let shared = Arc::new(FakeRemote::default());
    groups.set_groups(PROJECT, vec![decl(Vec::new())]);
    let harness = local(&groups, PROJECT, group_graph(&[]), 1);
    let run = "0190late";
    let state = Arc::new(ClearsAtSwap {
        inner: shared.clone(),
        lanes: harness.writer.clone(),
        run: Mutex::new(Some(run.to_string())),
    });
    groups.backings.lock().unwrap().insert(
        PROJECT.to_string(),
        GroupBacking::Remote {
            store: Arc::new(GroupStore::remote(
                state,
                policy(),
                Arc::new(InstantWaiter::default()),
            )),
            state: shared.clone(),
        },
    );
    put_design_entry(&harness, run, true);
    let jobs = GroupJobs::new(groups.clone());

    let start = cx
        .update(|cx| jobs.start_check(PROJECT, &group_job(run), cx))
        .unwrap();
    let refused = start.await.unwrap_err();

    assert!(refused.contains("cleared before its start"), "{refused}");
    assert_eq!(remote_record(&shared).design, Phase::NotRun);
    assert_eq!(job_entries(&harness), 0);
}

// The start check writes where the pick saw the records, as the job's end does: a job picked
// under the local authority checks its local phase even once the project's records moved to a
// remote, and one picked under a remote authority the project no longer has does not start.
#[gpui::test]
async fn the_start_check_follows_where_the_pick_saw_the_records(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    let shared = Arc::new(FakeRemote::default());
    groups.set_groups(PROJECT, vec![decl(Vec::new())]);
    let harness = local(&groups, PROJECT, group_graph(&[]), 1);
    let jobs = GroupJobs::new(groups.clone());

    // Picked locally, its phase written locally; the records now live on a remote.
    let local_run = "0190local";
    put_design_entry(&harness, local_run, false);
    put_record(
        &harness,
        &GroupRecord {
            design: running(local_run),
            ..GroupRecord::default()
        },
    );
    groups.backings.lock().unwrap().insert(
        PROJECT.to_string(),
        GroupBacking::Remote {
            store: Arc::new(GroupStore::remote(
                shared.clone(),
                policy(),
                Arc::new(InstantWaiter::default()),
            )),
            state: shared.clone(),
        },
    );
    let start = cx
        .update(|cx| jobs.start_check(PROJECT, &group_job(local_run), cx))
        .unwrap();
    assert_eq!(start.await, Ok(()));
    assert_eq!(
        remote_record(&shared),
        GroupRecord::default(),
        "nothing written remotely"
    );

    // Picked under a remote authority; the records are local again.
    let remote_run = "0190remote";
    put_design_entry(&harness, remote_run, true);
    groups.backings.lock().unwrap().insert(
        PROJECT.to_string(),
        GroupBacking::Local(harness.writer.clone()),
    );
    let start = cx
        .update(|cx| jobs.start_check(PROJECT, &group_job(remote_run), cx))
        .unwrap();
    let refused = start.await.unwrap_err();
    assert!(refused.contains("no longer on the remote"), "{refused}");
}

// The `status = done` write of a group whose file is done already is no error; any other
// refusal is.
#[test]
fn the_done_write_of_a_group_done_already_is_no_error() {
    use bongos_work_model::Status;
    use bongos_work_model::fixtures::{ctx, id_of, leaf as work_leaf, tree};

    let done = tree(vec![work_leaf("g", Status::Done)]);
    let already = AtomicBool::new(false);
    let refused = super::close_group(&done, &ctx(), &id_of(&done, "g"), &already);
    assert!(refused.is_err());
    assert!(already.load(Ordering::SeqCst));
    assert!(super::done_written(refused, true).is_ok());

    let open = tree(vec![work_leaf("g", Status::Open)]);
    let already = AtomicBool::new(false);
    let closed = super::close_group(&open, &ctx(), &id_of(&open, "g"), &already);
    assert!(closed.is_ok());
    assert!(!already.load(Ordering::SeqCst));
    assert!(super::done_written(closed, false).is_ok());

    let failed: Result<(), String> = Err("the work store did not answer".to_string());
    assert!(super::done_written(failed, false).is_err());
}
