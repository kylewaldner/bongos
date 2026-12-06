//! The writer's re-evaluation of steps parked on a prerequisite, over feature 20's runtime and
//! its scripted runner: the work tree and the pools are fakes the test changes, the released
//! rows are in a state store in a fresh temporary directory, and the clock is pinned and moved by
//! hand. Nothing sleeps and no process starts.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use bongos_lanes_model::LanesState;
use bongos_pools::{HoldLevel, ReleaseFilter};
use bongos_project_repo::StateWriter;
use bongos_unattended_model::usage::rfc3339;
use bongos_work_model::store::{Project, Task, WorkTree};
use bongos_work_model::{
    Kind, ResultKind, ResultState, Status, TaskFile, TaskResult, Todo, TodoState,
};
use bongos_workflow::runtime::fake::FakeRunner;
use bongos_workflow::runtime::{RunSpec, Runtime};
use bongos_workflow_model::{Event, Limits, NodeKey, PrereqWait, ResumeWhy, RunState, parse};
use chrono::Duration;
use gpui::{App, TestAppContext};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::env_tests::{AGENT, PROJECT, base, run_id, setup, writer};
use crate::prereq_waits::{PrereqSources, PrereqWaits, RunFacts};
use crate::wait_keeping::{RELEASED_PREFIX, ReleasedRow, WaitKeeper, row_key};
use crate::wait_keeping_tests::{FakePools, hold, row};

const SESSION: &str = "sess-prereq-0001";
const TOP: &str = "00000000-0000-7000-8000-000000000001";
const OWN: &str = "00000000-0000-7000-8000-000000000002";
const TARGET: &str = "00000000-0000-7000-8000-000000000003";
const GROUP: &str = "00000000-0000-7000-8000-000000000004";
const LEAF_A: &str = "00000000-0000-7000-8000-000000000005";
const LEAF_B: &str = "00000000-0000-7000-8000-000000000006";
const TODO: &str = "00000000-0000-7000-8000-000000000007";

fn work() -> NodeKey {
    NodeKey::new("work", 1)
}

fn report(target: &str) -> Value {
    json!({
        "bongos_prerequisite": {
            "target": target,
            "needs": "the parser module",
            "why": "the step calls it",
        }
    })
}

fn task(dir: &str, file: TaskFile, children: Vec<Task>) -> Task {
    Task {
        slug: dir.rsplit('/').next().unwrap_or(dir).to_string(),
        dir: PathBuf::from(format!("/synthetic/{dir}")),
        definition: None,
        pending: None,
        needs_conversion: false,
        done_hold: None,
        file: Some(file),
        artifacts: None,
        errors: Vec::new(),
        broken_edges: Vec::new(),
        files: BTreeMap::new(),
        hashes: BTreeMap::new(),
        children,
    }
}

fn todo(state: TodoState) -> Todo {
    Todo {
        id: Some(TODO.to_string()),
        name: "write the parser".to_string(),
        role: None,
        workflow: None,
        state,
        started: None,
        extra: Default::default(),
    }
}

/// A pull request leaf with one todo in `todo_state`, merged or not.
fn pr(id: &str, goal: &str, merged: bool, todo_state: TodoState) -> TaskFile {
    let mut file = TaskFile::new(goal, Kind::PrShip);
    file.id = id.to_string();
    file.todos = vec![todo(todo_state)];
    if merged {
        file.result = Some(TaskResult {
            kind: ResultKind::Pr,
            url: Some("https://example.invalid/pr/7".to_string()),
            state: Some(ResultState::Merged),
            urls: Vec::new(),
            extra: Default::default(),
        });
    }
    file
}

/// The project: the run's own task, the target leaf, and a group of two leaves.
fn tree(target: TaskFile, leaf_a: TaskFile, leaf_b: TaskFile) -> WorkTree {
    let mut group = TaskFile::new("Parser work", Kind::Other);
    group.id = GROUP.to_string();
    let mut top = TaskFile::new("App", Kind::Other);
    top.id = TOP.to_string();
    let group = task(
        "app/tasks/group",
        group,
        vec![
            task("app/tasks/group/tasks/lexer", leaf_a, Vec::new()),
            task("app/tasks/group/tasks/grammar", leaf_b, Vec::new()),
        ],
    );
    let top = task(
        "app",
        top,
        vec![
            task(
                "app/tasks/own",
                pr(OWN, "Use the parser", false, TodoState::Open),
                Vec::new(),
            ),
            task("app/tasks/parser", target, Vec::new()),
            group,
        ],
    );
    WorkTree {
        root: PathBuf::from("/synthetic"),
        projects: vec![Project {
            slug: "app".to_string(),
            file: None,
            task: top,
        }],
        ..WorkTree::default()
    }
}

fn open_tree() -> WorkTree {
    tree(
        pr(TARGET, "Add the parser", false, TodoState::Open),
        pr(LEAF_A, "Lexer", false, TodoState::Open),
        pr(LEAF_B, "Grammar", false, TodoState::Open),
    )
}

/// The runtime, the work tree and the lanes the re-evaluation reads.
struct Fake {
    runtime: Rc<RefCell<Runtime<FakeRunner>>>,
    tree: RefCell<Option<Arc<WorkTree>>>,
    lanes: RefCell<Option<LanesState>>,
    /// Each run with its task.
    runs: RefCell<Vec<(String, String)>>,
    clears: RefCell<u32>,
}

impl PrereqSources for Fake {
    fn tree(&self, _cx: &App) -> Option<Arc<WorkTree>> {
        self.tree.borrow().clone()
    }

    fn runs(&self, _project: &str, _cx: &App) -> Vec<RunFacts> {
        let runtime = self.runtime.borrow();
        self.runs
            .borrow()
            .iter()
            .filter_map(|(run, task)| {
                Some(RunFacts {
                    run: run.clone(),
                    task: task.clone(),
                    created: rfc3339(base()),
                    lane: None,
                    state: runtime.state(run)?,
                })
            })
            .collect()
    }

    fn lanes(&self, _project: &str, _cx: &App) -> Option<LanesState> {
        self.lanes.borrow().clone()
    }

    fn max_reports(&self, _cx: &App) -> u32 {
        3
    }

    fn clear(&self, run: &str, key: &NodeKey, text: &str, _cx: &mut App) -> Result<(), String> {
        *self.clears.borrow_mut() += 1;
        self.runtime
            .borrow_mut()
            .clear_prereq_wait(run, key, text)
            .map_err(|error| error.to_string())
    }
}

struct World {
    temp: TempDir,
    state: Arc<StateWriter>,
    pools: Rc<FakePools>,
    keeper: WaitKeeper,
    fake: Rc<Fake>,
    waits: PrereqWaits,
}

fn world(cx: &mut TestAppContext) -> World {
    setup(cx);
    let temp = TempDir::new().unwrap();
    let state = writer(&temp);
    let pools = FakePools::new(state.clone());
    let keeper = WaitKeeper::new(pools.clone());
    cx.update(|cx| crate::wait_keeping::install(keeper.clone(), cx));
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner.resumable = true;
    runner.session("work", SESSION);
    let mut runtime = Runtime::new(Limits::default(), runner);
    runtime.set_env_waits(true);
    let fake = Rc::new(Fake {
        runtime: Rc::new(RefCell::new(runtime)),
        tree: RefCell::new(Some(Arc::new(open_tree()))),
        lanes: RefCell::default(),
        runs: RefCell::default(),
        clears: RefCell::new(0),
    });
    let waits = PrereqWaits::new(fake.clone());
    World {
        temp,
        state,
        pools,
        keeper,
        fake,
        waits,
    }
}

impl World {
    /// Adds run `n` of the own task, its `work` node reporting `target` once, then done.
    fn park(&self, n: u32, target: &str) {
        let mut runtime = self.fake.runtime.borrow_mut();
        runtime
            .runner_mut()
            .script_next("work", report(target))
            .script("work", json!({ "summary": "done" }));
        runtime
            .add(RunSpec {
                id: run_id(n),
                definition: parse(AGENT).unwrap(),
                attempt_dir: self.temp.path().join(format!("runs/{n}/attempts/1")),
                loop_bound: 5,
            })
            .unwrap();
        drop(runtime);
        self.fake
            .runs
            .borrow_mut()
            .push((run_id(n), OWN.to_string()));
        self.settle();
    }

    /// Ticks the runtime and appends the waits the runs call for, as the engine does.
    fn settle(&self) {
        let since = rfc3339(base());
        for _ in 0..8 {
            let mut runtime = self.fake.runtime.borrow_mut();
            runtime.tick();
            runtime.record_prereq_waits(&|_, _, report| {
                PrereqWait::from_report(report, since.clone(), "Add the parser".to_string())
            });
        }
    }

    fn state(&self, n: u32) -> RunState {
        self.fake.runtime.borrow().state(&run_id(n)).unwrap()
    }

    fn parked(&self, n: u32) -> bool {
        self.state(n).prereq_waits.contains_key(&work())
    }

    fn set_tree(&self, tree: Option<WorkTree>) {
        *self.fake.tree.borrow_mut() = tree.map(Arc::new);
    }

    /// Keeps run `n`'s waits as the writer does at their start and at every tick.
    fn keep(&self, n: u32, cx: &mut TestAppContext) {
        let state = self.state(n);
        cx.update(|cx| self.keeper.keep_run_state(PROJECT, &run_id(n), &state, cx));
    }

    fn reevaluate(&self, cx: &mut TestAppContext) {
        let task = cx.update(|cx| self.waits.reevaluate_project(PROJECT, cx));
        cx.run_until_parked();
        drop(task);
    }

    fn released(&self, n: u32) -> Option<ReleasedRow> {
        row(
            &self.state,
            &row_key(RELEASED_PREFIX, &run_id(n), &Some(work())),
        )
    }

    fn resumes(&self) -> Vec<(NodeKey, Option<String>)> {
        self.fake.runtime.borrow().runner().resumes.clone()
    }
}

// A parked step lets its releasable pools (its lane job's too) go at once and every pool once
// it has waited 30 minutes, as an environment wait does.
#[gpui::test]
fn releasable_job_pools_go_at_once_and_all_after_thirty_minutes(cx: &mut TestAppContext) {
    let world = world(cx);
    world.park(1, TARGET);
    assert!(world.parked(1));
    *world.pools.releasable.borrow_mut() = vec![hold("gpu", HoldLevel::Job)];
    *world.pools.all.borrow_mut() = vec![hold("jobs", HoldLevel::Job)];
    world.keep(1, cx);
    assert_eq!(*world.pools.releases.borrow(), [ReleaseFilter::Releasable]);
    assert_eq!(*world.pools.with_job.borrow(), [true]);
    assert_eq!(
        world.released(1),
        Some(ReleasedRow {
            holds: vec![hold("gpu", HoldLevel::Job)],
            all: false
        })
    );
    // A parked step sends no notice of its own.
    assert!(world.pools.notices.borrow().is_empty());

    world.pools.now.set(base() + Duration::minutes(29));
    world.keep(1, cx);
    assert_eq!(world.released(1).unwrap().holds.len(), 1);
    world.pools.now.set(base() + Duration::minutes(30));
    world.keep(1, cx);
    assert_eq!(
        world.pools.releases.borrow().last(),
        Some(&ReleaseFilter::All)
    );
    assert_eq!(
        world.released(1),
        Some(ReleasedRow {
            holds: vec![hold("gpu", HoldLevel::Job), hold("jobs", HoldLevel::Job)],
            all: true
        })
    );
}

// The target merges: the wait asks for its pools again and, once they are held, clears; the
// step resumes the same session told the target arrived. A trigger while the pools are asked
// for starts no second clear, and a cleared wait does not clear twice.
#[gpui::test]
fn the_target_reaching_merged_clears_the_wait_reacquires_and_resumes_the_same_session(
    cx: &mut TestAppContext,
) {
    let world = world(cx);
    world.park(1, TARGET);
    *world.pools.releasable.borrow_mut() = vec![hold("gpu", HoldLevel::Run)];
    world.keep(1, cx);

    // Not there yet: the wait stays and nothing is asked for.
    world.reevaluate(cx);
    assert!(world.parked(1));
    assert!(world.pools.asked.borrow().is_empty());

    world.set_tree(Some(tree(
        pr(TARGET, "Add the parser", true, TodoState::Open),
        pr(LEAF_A, "Lexer", false, TodoState::Open),
        pr(LEAF_B, "Grammar", false, TodoState::Open),
    )));
    world.reevaluate(cx);
    assert_eq!(
        *world.pools.asked.borrow(),
        [vec![hold("gpu", HoldLevel::Run)]]
    );
    assert!(
        world.parked(1),
        "the wait clears only once its pools are held"
    );
    world.reevaluate(cx);
    assert_eq!(world.pools.asked.borrow().len(), 1);
    assert_eq!(*world.fake.clears.borrow(), 0);

    let grant = world.pools.grant.borrow_mut().take().unwrap();
    grant.send(Ok(())).unwrap();
    cx.run_until_parked();
    assert!(!world.parked(1));
    assert_eq!(world.released(1), None, "the row goes once they are held");
    assert_eq!(*world.fake.clears.borrow(), 1);

    world.settle();
    assert_eq!(
        world.resumes(),
        vec![(work(), None), (work(), Some(SESSION.to_string()))]
    );
    let events = world
        .fake
        .runtime
        .borrow()
        .events(&run_id(1))
        .unwrap()
        .to_vec();
    assert!(events.iter().any(|event| matches!(
        event,
        Event::PrereqWaitCleared { text, .. } if text
            == "The prerequisite Add the parser has reached merged; its result is \
                https://example.invalid/pr/7. Continue."
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        Event::SessionResumed { session_id, why: ResumeWhy::Prerequisite, .. } if session_id == SESSION
    )));
    assert!(world.state(1).ended.is_some());

    // Nothing is left to clear.
    world.reevaluate(cx);
    assert_eq!(*world.fake.clears.borrow(), 1);
}

#[gpui::test]
fn a_done_todo_clears_the_wait_and_resumes_the_same_session(cx: &mut TestAppContext) {
    let world = world(cx);
    world.park(1, &format!("{TARGET}/{TODO}"));
    world.reevaluate(cx);
    assert!(world.parked(1));
    world.set_tree(Some(tree(
        pr(TARGET, "Add the parser", false, TodoState::Done),
        pr(LEAF_A, "Lexer", false, TodoState::Open),
        pr(LEAF_B, "Grammar", false, TodoState::Open),
    )));
    world.reevaluate(cx);
    assert!(!world.parked(1));
    world.settle();
    assert_eq!(
        world.resumes(),
        vec![(work(), None), (work(), Some(SESSION.to_string()))]
    );
    let events = world
        .fake
        .runtime
        .borrow()
        .events(&run_id(1))
        .unwrap()
        .to_vec();
    assert!(events.iter().any(|event| matches!(
        event,
        Event::PrereqWaitCleared { text, .. } if text
            == "The prerequisite Add the parser: write the parser has reached done. Continue."
    )));
}

// A target that is already there when the step reports it: the first re-evaluation reruns the
// step at once, and the report still counts.
#[gpui::test]
fn a_target_already_reached_at_the_first_report_reruns_the_step_at_once(cx: &mut TestAppContext) {
    let world = world(cx);
    world.set_tree(Some(tree(
        pr(TARGET, "Add the parser", true, TodoState::Open),
        pr(LEAF_A, "Lexer", false, TodoState::Open),
        pr(LEAF_B, "Grammar", false, TodoState::Open),
    )));
    world.park(1, TARGET);
    world.reevaluate(cx);
    world.settle();
    let state = world.state(1);
    assert!(state.prereq_waits.is_empty());
    assert_eq!(state.prereq_reports.get(&work()), Some(&1));
    assert!(state.ended.is_some());
    assert_eq!(world.resumes().len(), 2);
}

#[gpui::test]
fn a_group_target_with_only_cancelled_leaves_never_clears(cx: &mut TestAppContext) {
    let world = world(cx);
    world.park(1, GROUP);
    let mut leaf_a = pr(LEAF_A, "Lexer", true, TodoState::Open);
    leaf_a.status = Status::Cancelled;
    let mut leaf_b = pr(LEAF_B, "Grammar", true, TodoState::Open);
    leaf_b.status = Status::Cancelled;
    world.set_tree(Some(tree(
        pr(TARGET, "Add the parser", false, TodoState::Open),
        leaf_a,
        leaf_b,
    )));
    world.reevaluate(cx);
    assert!(world.parked(1));
    assert_eq!(*world.fake.clears.borrow(), 0);
}

#[gpui::test]
fn a_target_removed_by_a_landing_never_clears(cx: &mut TestAppContext) {
    let world = world(cx);
    world.park(1, TARGET);
    let mut removed = open_tree();
    removed.projects[0]
        .task
        .children
        .retain(|task| task.id() != Some(TARGET));
    world.set_tree(Some(removed));
    world.reevaluate(cx);
    assert!(world.parked(1));
    assert_eq!(*world.fake.clears.borrow(), 0);
}

// The work tree cannot be read: the wait is kept, and the next trigger resolves it.
#[gpui::test]
fn a_reevaluation_that_cannot_read_the_work_tree_keeps_the_wait(cx: &mut TestAppContext) {
    let world = world(cx);
    world.park(1, TARGET);
    world.set_tree(None);
    world.reevaluate(cx);
    assert!(world.parked(1));
    world.set_tree(Some(tree(
        pr(TARGET, "Add the parser", true, TodoState::Open),
        pr(LEAF_A, "Lexer", false, TodoState::Open),
        pr(LEAF_B, "Grammar", false, TodoState::Open),
    )));
    world.reevaluate(cx);
    assert!(!world.parked(1));
}

// The fourth report of one node is counted from the log and cannot arrive: the re-evaluation
// leaves it parked.
#[gpui::test]
fn the_fourth_report_of_a_node_resolves_too_many_reports(cx: &mut TestAppContext) {
    let world = world(cx);
    world.park(1, TARGET);
    for _ in 0..3 {
        world
            .fake
            .runtime
            .borrow_mut()
            .runner_mut()
            .script_next("work", report(TARGET));
        world
            .fake
            .runtime
            .borrow_mut()
            .clear_prereq_wait(&run_id(1), &work(), "go on")
            .unwrap();
        world.settle();
    }
    let state = world.state(1);
    assert_eq!(state.prereq_reports.get(&work()), Some(&4));
    assert!(world.parked(1));
    let wait = state.prereq_waits[&work()].clone();
    let facts = bongos_unattended_model::prereq::ArrivalFacts {
        reports: 4,
        max_reports: 3,
        ..Default::default()
    };
    assert_eq!(
        bongos_unattended_model::prereq::resolve(&wait, &open_tree(), OWN, &facts),
        bongos_unattended_model::prereq::Resolved::CannotArrive(
            bongos_unattended_model::prereq::CannotArrive::TooManyReports { n: 4 }
        )
    );
    world.reevaluate(cx);
    assert!(world.parked(1));
    assert_eq!(*world.fake.clears.borrow(), 0);
}
