//! Tests of the checks engine: runs through fakes of the task source, the workflow runs, the
//! trees and the pools, with a counter for time. No test starts an agent or calls a model, and
//! none depends on the calendar.

use std::cell::{Cell, RefCell};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bongos_checks_model::evidence::EvidenceRecord;
use bongos_checks_model::section::Live;
use bongos_checks_model::verdict::{NoVerdictReason, Verdict};
use bongos_project_repo::{ProjectRepo, StateWriter};
use futures::channel::oneshot;
use gpui::{BorrowAppContext as _, Entity, Task, TestAppContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::command_logic::{
    DUMP_FILE, NO_TASK_MESSAGE, Target, choose_target, report_message, write_dump,
};
use crate::engine::{
    ChecksEngine, ChecksEvent, Refusal, RunChecksRequest, RunOutcome, RunReport, plan_rows,
};
use crate::evidence_store::{LIVE_NAMESPACE, scan_records, task_prefix};
use crate::live::{LiveRow, live_rows};
use crate::pin::master_definitions;
use crate::pools::CheckPoolsRegistry;
use crate::pools_tests::{FakeClock, FakePool};
use crate::settings::TaskChecksSettings;
use crate::task_source::{TaskChecks, TaskSource, effective_set_in};
use crate::task_tree::{ProjectRunTree, RunWorktrees, TaskTree};
use crate::test_support::{
    commit_everything, definition_toml, fixture_project, init_git_repo, write_file,
};
use crate::trees::{SecondTree, TaskTrees, TaskTreesRegistry};

pub(crate) const TASK: &str = "l1";
const TASK_NAME: &str = "Backfill";
const GROUP: &str = "g1";
const SCRIPTS: [&str; 3] = ["part-log", "check-log", "where-log"];

/// `tests` runs in three parts; `lint` is accepted by `tests`, so `tests` runs right after it.
const CHECKS: &str = "
[[checks.check]]
name = \"tests\"
run = \"checks/part-log\"
parts = 3

[[checks.check]]
name = \"lint\"
run = \"checks/check-log\"
or_accepted = \"tests\"

[[checks.check]]
name = \"docs\"
run = \"checks/check-log\"

[[checks.check]]
name = \"gpu\"
run = \"checks/check-log\"
needs = [\"gpu\"]
";

#[derive(Default)]
pub(crate) struct FakeSource {
    tasks: RefCell<std::collections::BTreeMap<String, TaskChecks>>,
    /// Whether the tasks' project is open by its id ([`World::open_project`]); off, none is.
    open: Cell<bool>,
    /// The open project repository of each project task ([`World::open_project_task`]).
    project_tasks: RefCell<std::collections::BTreeMap<String, ProjectRepo>>,
}

impl TaskSource for FakeSource {
    fn task(&self, task_id: &str, _: &gpui::App) -> Option<TaskChecks> {
        self.tasks.borrow().get(task_id).cloned()
    }

    fn project(&self, project_id: &str, cx: &gpui::App) -> Option<ProjectRepo> {
        if !self.open.get() {
            return None;
        }
        self.projects(cx)
            .into_iter()
            .find(|repo| repo.location().id == project_id)
    }

    fn projects(&self, _: &gpui::App) -> Vec<ProjectRepo> {
        self.tasks
            .borrow()
            .values()
            .map(|task| task.project.clone())
            .take(1)
            .collect()
    }

    fn project_of_task(&self, task_id: &str, _: &gpui::App) -> Option<ProjectRepo> {
        self.project_tasks.borrow().get(task_id).cloned()
    }
}

/// The workflow engine's answers, set by the test; it is only ever asked.
#[derive(Default)]
pub(crate) struct FakeRuns {
    active: RefCell<Option<(String, PathBuf)>>,
    ended: RefCell<Option<(String, PathBuf)>>,
    asked: Cell<u32>,
    /// The worktree of every fan-out branch.
    pub(crate) branch: RefCell<Option<PathBuf>>,
    /// What every project run works on.
    pub(crate) project_run: RefCell<Option<ProjectRunTree>>,
    /// The project repository the engine placed every run in.
    pub(crate) placed: RefCell<Option<ProjectRepo>>,
    /// The task every run works on when set, in place of `l1`: `Some(None)` is no task.
    pub(crate) task: RefCell<Option<Option<String>>>,
    /// The workflow every run runs, when set.
    pub(crate) workflow: RefCell<Option<String>>,
}

impl RunWorktrees for FakeRuns {
    fn active(&self, _: &str, _: &gpui::App) -> Option<(String, PathBuf)> {
        self.asked.set(self.asked.get() + 1);
        self.active.borrow().clone()
    }

    fn last_ended(&self, _: &str, _: &gpui::App) -> Option<(String, PathBuf)> {
        self.ended.borrow().clone()
    }

    /// Every workflow run works on the task `l1`, unless the test set another answer.
    fn task_of(&self, _: &str, _: &gpui::App) -> Option<String> {
        self.task
            .borrow()
            .clone()
            .unwrap_or_else(|| Some(TASK.to_string()))
    }

    fn branch_worktree(&self, _: &str, _: &str, _: u32, _: &gpui::App) -> Option<PathBuf> {
        self.branch.borrow().clone()
    }

    fn project_run(&self, _: &str, _: &gpui::App) -> Option<ProjectRunTree> {
        self.project_run.borrow().clone()
    }

    fn project_of_run(&self, _: &str, _: &gpui::App) -> Option<ProjectRepo> {
        self.placed.borrow().clone()
    }

    fn workflow_of(&self, _: &str, _: &gpui::App) -> Option<String> {
        self.workflow.borrow().clone()
    }
}

struct FakeTips(PathBuf);

impl TaskTrees for FakeTips {
    fn tip(&self, _: &str, _: &str) -> Option<PathBuf> {
        Some(self.0.clone())
    }

    fn second_tree(&self, _: &str, _: &str) -> SecondTree {
        SecondTree::Unavailable
    }

    fn env(&self, _: &str, _: &str) -> Vec<(String, String)> {
        Vec::new()
    }
}

/// Fields drop in order: the engine and the project go before the folder holding them.
pub(crate) struct World {
    source: Rc<FakeSource>,
    pub(crate) runs: Rc<FakeRuns>,
    pub(crate) events: Rc<RefCell<Vec<ChecksEvent>>>,
    pub(crate) engine: Entity<ChecksEngine>,
    pub(crate) repo: ProjectRepo,
    pub(crate) tree: PathBuf,
    pub(crate) output: PathBuf,
    pub(crate) index: PathBuf,
    _root: TempDir,
}

/// A project whose master holds the fixture scripts and the checks of task `l1`.
fn project(root: &TempDir, checks: &str) -> ProjectRepo {
    let repo = fixture_project(root);
    let repository = repo.location().repository.clone();
    let task_file = repository.join("definitions/tasks/backfill/task.toml");
    std::fs::write(&task_file, definition_toml(TASK, TASK_NAME, checks)).unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("test-fixtures");
    let checks = repository.join("definitions/checks");
    std::fs::create_dir_all(&checks).unwrap();
    for script in SCRIPTS {
        let target = checks.join(script);
        std::fs::copy(fixtures.join(script), &target).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    commit_everything(&repository, "add checks");
    repo
}

/// A git working tree whose test output is ignored, so a run never changes its key.
fn work_tree(root: &TempDir) -> PathBuf {
    let tree = root.path().join("tree");
    std::fs::create_dir_all(&tree).unwrap();
    init_git_repo(&tree);
    write_file(
        &tree,
        ".gitignore",
        "runs\norder\nblock-at\nno-verdict-at\nignore-term\nblocked-*\nscope-*\nitems-*\n",
    );
    write_file(&tree, "src/lib.rs", "pub fn one() {}\n");
    commit_everything(&tree, "start");
    tree
}

impl World {
    /// A world with the project, the task `l1` (with `worktree` as its file's worktree when
    /// `with_tree`) and the group `g1`, which has no checks.
    pub(crate) fn new(cx: &mut TestAppContext, with_tree: bool) -> Self {
        Self::with_clock(cx, with_tree, FakeClock::automatic())
    }

    fn with_clock(cx: &mut TestAppContext, with_tree: bool, clock: Rc<FakeClock>) -> Self {
        Self::with_checks(cx, with_tree, clock, CHECKS)
    }

    /// A world whose task `l1` declares `checks`.
    pub(crate) fn with_checks(
        cx: &mut TestAppContext,
        with_tree: bool,
        clock: Rc<FakeClock>,
        checks: &str,
    ) -> Self {
        let root = TempDir::new().unwrap();
        let repo = project(&root, checks);
        let tree = work_tree(&root);
        let output = root.path().join("output");
        let index = root.path().join("index");
        let source = Rc::new(FakeSource::default());
        let runs = Rc::new(FakeRuns::default());
        let events = Rc::new(RefCell::new(Vec::new()));
        let counter = Arc::new(AtomicU64::new(0));
        let engine = cx.update(|cx| {
            let store = SettingsStore::new(cx, &settings::default_settings());
            cx.set_global(store);
            release_channel::init(semver::Version::new(0, 0, 0), cx);
            TaskChecksSettings::register(cx);
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    let checks = content.task_checks.get_or_insert_default();
                    checks.enabled = Some(true);
                    checks.kill_grace_seconds = Some(1);
                    // These tests run real scripts; they do not depend on a sandbox.
                    content.confinement.get_or_insert_default().task_checks = Some(false);
                });
            });
            let engine = ChecksEngine::new(
                source.clone(),
                runs.clone(),
                clock.clone(),
                // A counter, never the wall clock.
                Arc::new(move || {
                    let n = counter.fetch_add(1, Ordering::SeqCst);
                    format!(
                        "2026-03-01T{:02}:{:02}:{:02}Z",
                        n / 3600,
                        n / 60 % 60,
                        n % 60
                    )
                }),
            );
            let engine = ChecksEngine::install(engine, cx);
            let seen = events.clone();
            cx.subscribe(&engine, move |_, event: &ChecksEvent, _| {
                seen.borrow_mut().push(event.clone())
            })
            .detach();
            engine
        });
        let world = Self {
            source,
            runs,
            events,
            engine,
            repo,
            tree: tree.clone(),
            output,
            index,
            _root: root,
        };
        for (id, name) in [(TASK, TASK_NAME), (GROUP, "Invoicing")] {
            let task = world.task(id, name, with_tree.then(|| tree.clone()));
            world.source.tasks.borrow_mut().insert(id.to_string(), task);
        }
        world
    }

    fn task(&self, id: &str, name: &str, worktree: Option<PathBuf>) -> TaskChecks {
        TaskChecks {
            task_id: id.to_string(),
            name: name.to_string(),
            repo: Some("app".to_string()),
            worktree,
            set: effective_set_in(&master_definitions(&self.repo), id, &|_| false)
                .expect("the definitions parse"),
            project: self.repo.clone(),
            base_branch: Some("main".to_string()),
            output_dir: self.output.clone(),
            index_dir: self.index.clone(),
            code_repositories: vec![self.tree.clone()],
            state: None,
        }
    }

    /// Trusts the linked worktrees of the repository at `repository` for every known task, as
    /// a configured code repository.
    pub(crate) fn trust(&self, repository: &Path) {
        for task in self.source.tasks.borrow_mut().values_mut() {
            task.code_repositories.push(repository.to_path_buf());
        }
    }

    /// Another engine over the same task source, runs and clock, as a relaunched bongos would
    /// have; not the global one.
    pub(crate) fn second_engine(&self, cx: &mut TestAppContext) -> Entity<ChecksEngine> {
        use gpui::AppContext as _;
        let engine = ChecksEngine::new(
            self.source.clone(),
            self.runs.clone(),
            self.engine.read_with(cx, |engine, _| engine.clock.clone()),
            Arc::new(|| "2026-03-01T12:00:00Z".to_string()),
        );
        cx.update(|cx| cx.new(|_| engine))
    }

    pub(crate) fn run(
        &self,
        cx: &mut TestAppContext,
        request: RunChecksRequest,
    ) -> Task<RunReport> {
        self.engine.update(cx, |engine, cx| engine.run(request, cx))
    }

    pub(crate) fn only(&self, checks: &[&str]) -> RunChecksRequest {
        RunChecksRequest {
            checks: Some(checks.iter().map(|check| check.to_string()).collect()),
            ..RunChecksRequest::person(TASK)
        }
    }

    /// Forgets every task, as an engine whose Work store knows none of them.
    pub(crate) fn forget_tasks(&self) {
        self.source.tasks.borrow_mut().clear();
    }

    /// Opens the tasks' project by its id, as an open project repository: the flaky filing
    /// reads its master's registry and lands its changes there.
    pub(crate) fn open_project(&self) {
        self.source.open.set(true);
    }

    /// Opens the world's project as the repository of project task `task_id`, and the one the
    /// engine placed every run in.
    pub(crate) fn open_project_task(&self, task_id: &str) {
        self.source
            .project_tasks
            .borrow_mut()
            .insert(task_id.to_string(), self.repo.clone());
        *self.runs.placed.borrow_mut() = Some(self.repo.clone());
    }

    /// Changes what the engine knows of task `l1`.
    pub(crate) fn change_task(&self, change: impl FnOnce(&mut TaskChecks)) {
        if let Some(task) = self.source.tasks.borrow_mut().get_mut(TASK) {
            change(task);
        }
    }

    /// The folder holding everything of the world.
    pub(crate) fn root(&self) -> &Path {
        self._root.path()
    }

    pub(crate) fn writer(&self) -> Arc<StateWriter> {
        self.repo.state().unwrap().writer().unwrap().clone()
    }

    /// The records of `check`, oldest first.
    pub(crate) fn records(&self, check: &str) -> Vec<EvidenceRecord> {
        let mut records: Vec<EvidenceRecord> = self
            .writer()
            .read(|read| scan_records(read, &task_prefix(TASK)))
            .unwrap()
            .into_iter()
            .filter(|record| record.check == check)
            .collect();
        records.sort_by(|a, b| a.id.cmp(&b.id));
        records
    }

    pub(crate) fn write(&self, name: &str, text: &str) {
        std::fs::write(self.tree.join(name), text).unwrap();
    }

    pub(crate) fn lines(&self, name: &str) -> Vec<String> {
        std::fs::read_to_string(self.tree.join(name))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    pub(crate) fn forget(&self, name: &str) {
        std::fs::remove_file(self.tree.join(name)).ok();
    }

    /// The checks that ended, in order, with their verdicts.
    fn finished(&self) -> Vec<(String, Verdict)> {
        self.events
            .borrow()
            .iter()
            .filter_map(|event| match event {
                ChecksEvent::Finished { check, verdict, .. } => {
                    Some((check.clone(), verdict.clone()))
                }
                _ => None,
            })
            .collect()
    }

    fn task_tree(&self, cx: &mut TestAppContext, task: &TaskChecks) -> Option<TaskTree> {
        self.engine
            .read_with(cx, |engine, cx| engine.task_tree(task, cx))
    }
}

fn names(report: &RunReport) -> Vec<&str> {
    report
        .results()
        .iter()
        .map(|result| result.check.as_str())
        .collect()
}

fn class(verdict: &Verdict) -> &'static str {
    match verdict {
        Verdict::Pass => "pass",
        Verdict::Fail => "fail",
        Verdict::NoVerdict(_) => "no verdict",
    }
}

#[gpui::test]
async fn engine_run_checks_runs_in_set_order_and_needs_no_agent_or_model(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new(cx, true);

    let report = world.run(cx, RunChecksRequest::person(TASK)).await;

    // The set says tests, lint, docs, gpu; lint names tests in `or_accepted`, so tests runs right
    // after lint.
    assert_eq!(names(&report), ["lint", "tests", "docs", "gpu"]);
    assert!(
        report
            .results()
            .iter()
            .all(|result| result.verdict == Verdict::Pass && result.record_id.is_some()),
        "{report:?}"
    );
    assert!(!report.cancelled());
    // One after another: the one-part checks logged their names in that order, and the three
    // parts of `tests` ran once each.
    assert_eq!(world.lines("order"), ["lint", "docs", "gpu"]);
    assert_eq!(world.lines("runs"), ["1", "2", "3"]);
    for check in ["lint", "tests", "docs", "gpu"] {
        assert_eq!(world.records(check).len(), 1, "{check}");
    }
    // No agent and no model: nothing but the seams was consulted, and no workflow engine, the
    // only thing that starts an agent, exists in this app.
    assert!(world.runs.asked.get() > 0, "the run asked for the tree");
    cx.update(|cx| {
        assert!(cx.try_global::<bongos_workflow::WorkflowEngine>().is_none());
    });
    // The section reads the records the run wrote.
    let status = world
        .engine
        .read_with(cx, |engine, cx| engine.status(TASK, cx))
        .expect("the task is known");
    assert_eq!(status.section.header, "all required checks pass");
    assert_eq!(status.section.rows.len(), 4);
    assert!(!status.running);
}

#[gpui::test]
async fn engine_events_report_each_part_and_the_verdict_of_each_check(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new(cx, true);

    let report = world.run(cx, world.only(&["tests"])).await;
    assert_eq!(names(&report), ["tests"]);

    let events = world.events.borrow().clone();
    let at = events
        .iter()
        .position(|event| matches!(event, ChecksEvent::Finished { .. }))
        .expect("a Finished event");
    assert_eq!(
        events[at],
        ChecksEvent::Finished {
            task_id: TASK.to_string(),
            check: "tests".to_string(),
            verdict: Verdict::Pass,
        }
    );
    // The run started, each of the three parts started, and the record ended: all before the
    // verdict, each telling the view to redraw.
    let before = events[..at]
        .iter()
        .filter(|event| matches!(event, ChecksEvent::Changed { task_id } if task_id == TASK))
        .count();
    assert!(before >= 5, "{before} Changed events: {events:?}");
    assert!(matches!(events.last(), Some(ChecksEvent::Changed { .. })));
    assert_eq!(world.finished().len(), 1);
}

#[gpui::test]
async fn engine_run_check_runs_one_named_check_only(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new(cx, true);

    let report = world.run(cx, world.only(&["docs"])).await;

    assert_eq!(names(&report), ["docs"]);
    assert_eq!(world.lines("order"), ["docs"]);
    assert!(world.records("lint").is_empty());
    assert!(world.records("tests").is_empty());
}

#[gpui::test]
async fn engine_a_task_with_no_tree_is_refused_with_the_reason(cx: &mut TestAppContext) {
    let world = World::new(cx, false);

    let report = world.run(cx, RunChecksRequest::person(TASK)).await;

    let refusal = report.refusal().expect("refused").clone();
    assert_eq!(
        refusal,
        Refusal::NoTree {
            task: TASK_NAME.to_string()
        }
    );
    assert_eq!(
        refusal.to_string(),
        "Backfill has no working tree; checks need one"
    );
    assert!(matches!(
        refusal.no_verdict(),
        Some(NoVerdictReason::TreeUnavailable(_))
    ));
    assert!(report.results().is_empty());
    assert!(world.records("tests").is_empty());
    assert!(world.events.borrow().is_empty());
    // The section says the same.
    let status = world
        .engine
        .read_with(cx, |engine, cx| engine.status(TASK, cx))
        .unwrap();
    assert_eq!(status.section.header, "not done: no tree to check");
}

#[gpui::test]
async fn engine_a_task_with_no_checks_is_refused_with_the_reason(cx: &mut TestAppContext) {
    let world = World::new(cx, true);

    let group = world.run(cx, RunChecksRequest::person(GROUP)).await;
    let unknown = world.run(cx, RunChecksRequest::person("nobody")).await;
    let missing = world.run(cx, world.only(&["nothing"])).await;

    assert_eq!(
        group.refusal().map(ToString::to_string).as_deref(),
        Some("Invoicing has no checks")
    );
    assert_eq!(
        unknown.refusal().map(ToString::to_string).as_deref(),
        Some("nobody has no checks")
    );
    assert_eq!(
        missing.refusal().map(ToString::to_string).as_deref(),
        Some("Backfill has no check named nothing")
    );
    assert!(world.events.borrow().is_empty());
}

#[gpui::test]
async fn engine_cancel_keeps_the_finished_parts_and_the_next_run_resumes_there(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let world = World::new(cx, true);
    world.write("block-at", "2\n");
    let blocked = world.tree.join("blocked-2");
    let (reached, reaching) = oneshot::channel();
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !blocked.exists() {
            assert!(std::time::Instant::now() < deadline, "part 2 never started");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        reached.send(()).ok();
    });

    let first = world.run(cx, world.only(&["tests"]));
    reaching.await.unwrap();
    // One run per task: a second request while one is live is refused.
    let second = world.run(cx, world.only(&["tests"])).await;
    assert_eq!(
        second.refusal(),
        Some(&Refusal::Running {
            task: TASK_NAME.to_string()
        })
    );
    assert!(world.engine.update(cx, |engine, _| engine.cancel(TASK)));
    let report = first.await;

    assert!(report.cancelled());
    assert_eq!(
        report.results()[0].verdict,
        Verdict::NoVerdict(NoVerdictReason::Cancelled)
    );
    let records = world.records("tests");
    assert_eq!(records.len(), 1);
    let parts: Vec<(u32, bool)> = records[0]
        .parts
        .iter()
        .map(|part| (part.n, part.verdict.is_pass()))
        .collect();
    assert_eq!(
        parts,
        [(1, true), (2, false)],
        "part 1 passed before the stop; part 2 ended cancelled and is run again"
    );
    assert!(
        !world
            .engine
            .read_with(cx, |engine, _| engine.is_running(TASK))
    );
    // Nothing is left to cancel.
    assert!(!world.engine.update(cx, |engine, _| engine.cancel(TASK)));

    world.forget("block-at");
    world.forget("runs");
    let resumed = world.run(cx, world.only(&["tests"])).await;

    assert_eq!(resumed.results()[0].verdict, Verdict::Pass);
    assert_eq!(world.lines("runs"), ["2", "3"], "part 1 was not run again");
    let records = world.records("tests");
    assert_eq!(records.len(), 2);
    let parts: Vec<u32> = records[1].parts.iter().map(|part| part.n).collect();
    assert_eq!(parts, [1, 2, 3]);
    assert_eq!(records[1].parts[0].started, records[0].parts[0].started);
}

#[gpui::test]
async fn engine_the_same_tree_twice_gives_the_same_verdict_class_and_two_records(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let world = World::new(cx, true);

    let first = world.run(cx, world.only(&["tests"])).await;
    // Without `clean` a finished record of the same key is the answer: no part runs again.
    let again = world.run(cx, world.only(&["tests"])).await;
    assert_eq!(first.results()[0].record_id, again.results()[0].record_id);
    assert_eq!(world.lines("runs"), ["1", "2", "3"]);
    assert_eq!(world.records("tests").len(), 1);

    // A clean run starts over on the same tree: a second record, the same class of verdict.
    let clean = world
        .run(
            cx,
            RunChecksRequest {
                clean: true,
                ..world.only(&["tests"])
            },
        )
        .await;

    assert_eq!(world.lines("runs"), ["1", "2", "3", "1", "2", "3"]);
    let records = world.records("tests");
    assert_eq!(records.len(), 2);
    assert_ne!(records[0].id, records[1].id);
    assert_eq!(records[0].tree_key, records[1].tree_key);
    assert_eq!(class(&records[0].verdict), class(&records[1].verdict));
    assert_eq!(
        class(&first.results()[0].verdict),
        class(&clean.results()[0].verdict)
    );
}

#[gpui::test]
async fn engine_waiting_for_a_pool_emits_waiting_and_shows_the_live_row(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let clock = FakeClock::manual();
    let world = World::with_clock(cx, true, clock.clone());
    let pool = FakePool::new("gpu", 1, clock);
    let other = pool.hold("other run", 1);
    cx.update(|cx| CheckPoolsRegistry::set(Rc::new(pool.clone()), cx));

    let (waiting, waited) = oneshot::channel();
    let waiting = RefCell::new(Some(waiting));
    cx.update(|cx| {
        cx.subscribe(&world.engine, move |_, event: &ChecksEvent, _| {
            if matches!(event, ChecksEvent::Waiting { .. })
                && let Some(waiting) = waiting.borrow_mut().take()
            {
                waiting.send(()).ok();
            }
        })
        .detach()
    });

    let report = world.run(cx, world.only(&["gpu"]));
    waited.await.unwrap();

    assert!(world.events.borrow().contains(&ChecksEvent::Waiting {
        task_id: TASK.to_string(),
        check: "gpu".to_string(),
        pool: "gpu".to_string(),
        position: 1,
    }));
    let status = world
        .engine
        .read_with(cx, |engine, cx| engine.status(TASK, cx))
        .unwrap();
    assert!(status.running);
    assert_eq!(
        status.live.get("gpu"),
        Some(&Live::Waiting {
            pool: "gpu".to_string(),
            place: 1,
            secs: 0
        })
    );
    assert!(
        world.lines("order").is_empty(),
        "no process ran while waiting"
    );

    drop(other);
    let report = report.await;
    assert_eq!(report.results()[0].verdict, Verdict::Pass);
    assert_eq!(world.lines("order"), ["gpu"]);
    pool.assert_all_released();
}

#[gpui::test]
fn engine_the_tree_is_the_active_runs_worktree_and_falls_back_in_order(cx: &mut TestAppContext) {
    let world = World::new(cx, false);
    let folders = TempDir::new().unwrap();
    let dir = |name: &str| {
        let path = folders.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        path
    };
    let (active, tip, ended, file) = (dir("active"), dir("tip"), dir("ended"), dir("file"));
    let own = |worktree: Option<&Path>, repo: Option<&str>| TaskChecks {
        repo: repo.map(str::to_string),
        worktree: worktree.map(Path::to_path_buf),
        ..world.task(TASK, TASK_NAME, None)
    };
    let tree = |path: &Path, run: Option<&str>| {
        Some(TaskTree {
            path: path.to_path_buf(),
            run: run.map(str::to_string),
        })
    };

    // No source has a tree.
    assert_eq!(world.task_tree(cx, &own(None, Some("app"))), None);
    // A worktree that is gone is no tree either.
    let gone = folders.path().join("gone");
    assert_eq!(world.task_tree(cx, &own(Some(&gone), Some("app"))), None);
    // The `worktree` of the task's file.
    assert_eq!(
        world.task_tree(cx, &own(Some(&file), Some("app"))),
        tree(&file, None)
    );
    // The last ended run's worktree while it exists, before the file's.
    *world.runs.ended.borrow_mut() = Some(("run-1".to_string(), ended.clone()));
    assert_eq!(
        world.task_tree(cx, &own(Some(&file), Some("app"))),
        tree(&ended, Some("run-1"))
    );
    *world.runs.ended.borrow_mut() = Some(("run-1".to_string(), gone));
    assert_eq!(
        world.task_tree(cx, &own(Some(&file), Some("app"))),
        tree(&file, None)
    );
    *world.runs.ended.borrow_mut() = Some(("run-1".to_string(), ended.clone()));
    // The tree a lane serves, before an ended run's; a task that names no repository has none.
    cx.update(|cx| TaskTreesRegistry::set(Rc::new(FakeTips(tip.clone())), cx));
    assert_eq!(
        world.task_tree(cx, &own(Some(&file), Some("app"))),
        tree(&tip, None)
    );
    assert_eq!(
        world.task_tree(cx, &own(Some(&file), None)),
        tree(&ended, Some("run-1"))
    );
    // The active run's worktree before everything.
    *world.runs.active.borrow_mut() = Some(("run-2".to_string(), active.clone()));
    assert_eq!(
        world.task_tree(cx, &own(Some(&file), Some("app"))),
        tree(&active, Some("run-2"))
    );
    assert_eq!(
        world.task_tree(cx, &own(None, None)),
        tree(&active, Some("run-2"))
    );
}

#[gpui::test]
fn engine_the_order_puts_an_accepting_check_after_the_check_that_names_it(cx: &mut TestAppContext) {
    let world = World::new(cx, true);
    let task = world.source.tasks.borrow()[TASK].clone();
    let order = |only: Option<&[&str]>| -> Result<Vec<String>, Refusal> {
        let only: Option<Vec<String>> =
            only.map(|names| names.iter().map(|name| name.to_string()).collect());
        plan_rows(&task, only.as_deref())
            .map(|rows| rows.into_iter().map(|row| row.decl.name).collect())
    };

    assert_eq!(order(None).unwrap(), ["lint", "tests", "docs", "gpu"]);
    assert_eq!(order(Some(&["gpu", "tests"])).unwrap(), ["tests", "gpu"]);
    assert_eq!(
        order(Some(&["tests", "nothing"])),
        Err(Refusal::UnknownCheck {
            task: TASK_NAME.to_string(),
            check: "nothing".to_string()
        })
    );
    let group = world.source.tasks.borrow()[GROUP].clone();
    assert_eq!(
        plan_rows(&group, None),
        Err(Refusal::NoChecks {
            task: "Invoicing".to_string()
        })
    );
}

#[gpui::test]
async fn engine_dump_names_the_checks_rows_verdicts_and_key_inputs_only(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new(cx, true);
    world.run(cx, world.only(&["docs"])).await;

    let text = world
        .engine
        .read_with(cx, |engine, cx| engine.dump(TASK, cx))
        .expect("the task is known");

    assert!(text.starts_with("task: Backfill (l1)\n"), "{text}");
    assert!(text.contains(&format!("tree: {}", world.tree.display())));
    let docs = text
        .lines()
        .find(|line| line.starts_with("check docs |"))
        .expect("the docs line");
    assert!(docs.contains("last verdict pass"), "{docs}");
    assert!(docs.contains("tree key "), "{docs}");
    assert!(docs.contains("key inputs "), "{docs}");
    assert!(docs.contains("fresh"), "{docs}");
    let lint = text
        .lines()
        .find(|line| line.starts_with("check lint |"))
        .expect("the lint line");
    assert!(lint.contains("last verdict none"), "{lint}");
    assert!(text.contains("\nrows:\n"), "{text}");
    assert!(text.contains("\n  docs | own | required | pass"), "{text}");
    // Nothing of the process environment is written.
    let path = std::env::var("PATH").unwrap_or_default();
    assert!(path.is_empty() || !text.contains(&path));

    let logs = TempDir::new().unwrap();
    let written = write_dump(logs.path(), &text).unwrap();
    assert_eq!(written, logs.path().join(DUMP_FILE));
    assert_eq!(std::fs::read_to_string(written).unwrap(), text);
    assert_eq!(DUMP_FILE, "task-checks.txt");
}

#[test]
fn commands_act_on_the_task_at_point_else_pick_among_those_with_checks() {
    let some = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
    assert_eq!(
        choose_target(Some("a".to_string()), some(&["b", "c"])),
        Target::Task("a".to_string())
    );
    assert_eq!(
        choose_target(None, some(&["b", "c"])),
        Target::Pick(some(&["b", "c"]))
    );
    assert_eq!(choose_target(None, Vec::new()), Target::NoTasks);
    assert_eq!(NO_TASK_MESSAGE, "No task with checks to act on");
}

#[test]
fn commands_say_how_a_run_ended_or_why_it_was_refused() {
    let report = |outcome| RunReport {
        task_id: TASK.to_string(),
        outcome,
    };
    let result = |check: &str, verdict| crate::engine::CheckResult {
        check: check.to_string(),
        verdict,
        record_id: None,
    };
    let ran = |results, cancelled| report(RunOutcome::Ran { results, cancelled });

    assert_eq!(
        report_message(
            TASK_NAME,
            &report(RunOutcome::Refused(Refusal::NoChecks {
                task: TASK_NAME.to_string()
            }))
        ),
        "Backfill has no checks"
    );
    assert_eq!(
        report_message(
            TASK_NAME,
            &ran(
                vec![result("a", Verdict::Pass), result("b", Verdict::Pass)],
                false
            )
        ),
        "Checks of Backfill: all 2 pass"
    );
    assert_eq!(
        report_message(
            TASK_NAME,
            &ran(
                vec![
                    result("a", Verdict::Fail),
                    result("b", Verdict::NoVerdict(NoVerdictReason::Interrupted)),
                    result("c", Verdict::Pass),
                ],
                false
            )
        ),
        "Checks of Backfill: failing: a; no verdict: b"
    );
    assert_eq!(
        report_message(TASK_NAME, &ran(Vec::new(), true)),
        "Checks of Backfill stopped"
    );
}

/// `suite` runs in four parts, one after another, each holding a slot of the pool `gpu`.
pub(crate) const DRAIN_CHECKS: &str = "
[[checks.check]]
name = \"suite\"
run = \"checks/part-log\"
parts = 4
needs = [\"gpu\"]

[[checks.check]]
name = \"docs\"
run = \"checks/check-log\"
";

/// The rows of `checks.live` in the world's store.
fn stored_live(world: &World) -> std::collections::BTreeMap<String, LiveRow> {
    world.writer().read(|read| live_rows(read)).unwrap()
}

/// Every key of `checks.live`, `part/` rows or not.
pub(crate) fn live_keys(world: &World) -> Vec<String> {
    world
        .writer()
        .read(|read| read.kv(LIVE_NAMESPACE).scan(""))
        .unwrap()
        .into_iter()
        .map(|(key, _)| key)
        .collect()
}

/// A receiver that resolves once part `part` of the tree's blocking script has started.
pub(crate) fn when_blocked(world: &World, part: u32) -> oneshot::Receiver<()> {
    let blocked = world.tree.join(format!("blocked-{part}"));
    let (reached, reaching) = oneshot::channel();
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !blocked.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "the part never started"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        reached.send(()).ok();
    });
    reaching
}

/// Waits for `task`, which ends only once real processes have ended, without parking the test
/// scheduler: one park may not outlast a part that a loaded machine is slow to stop.
pub(crate) fn finish<T: 'static>(cx: &mut TestAppContext, task: Task<T>) -> T {
    let mut task = std::pin::pin!(task);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        cx.run_until_parked();
        if let Some(value) = futures::FutureExt::now_or_never(task.as_mut()) {
            return value;
        }
        assert!(std::time::Instant::now() < deadline, "the task never ended");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Runs the scheduler until `done` holds, polling with a generous hang guard: for what real
/// processes (git among them) must finish first, which one park may not outlast.
pub(crate) fn settle_until(cx: &mut TestAppContext, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        cx.run_until_parked();
        if done() {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "never happened: {what}"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

pub(crate) fn set_kill_grace(cx: &mut TestAppContext, seconds: u32) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content
                    .task_checks
                    .get_or_insert_default()
                    .kill_grace_seconds = Some(seconds);
            });
        });
    });
}

type Stopped = Vec<(bongos_workflow::RunId, bongos_workflow_model::NodeKey)>;

/// Starts `request` (of `suite`) and waits until its third part blocks (parts 1 and 2 passed).
async fn start_blocked_at_part_three(
    world: &World,
    cx: &mut TestAppContext,
    request: RunChecksRequest,
) -> Task<RunReport> {
    world.write("block-at", "3\n");
    let blocked = when_blocked(world, 3);
    let run = world.run(cx, request);
    blocked.await.unwrap();
    cx.run_until_parked();
    assert!(
        !live_keys(world).is_empty(),
        "the running suite has a live row"
    );
    run
}

/// Starts `suite`, waits until its third part blocks (parts 1 and 2 passed), drains, and returns
/// the run's report, what the drain returned and how long the drain took.
async fn drain_during_part_three(
    world: &World,
    cx: &mut TestAppContext,
) -> (RunReport, Stopped, std::time::Duration) {
    drain_request_during_part_three(world, cx, world.only(&["suite"])).await
}

async fn drain_request_during_part_three(
    world: &World,
    cx: &mut TestAppContext,
    request: RunChecksRequest,
) -> (RunReport, Stopped, std::time::Duration) {
    let run = start_blocked_at_part_three(world, cx, request).await;

    // Real time only measures the drain against the grace; no outcome depends on the calendar.
    let began = std::time::Instant::now();
    let drain = world.engine.update(cx, |engine, cx| engine.drain(cx));
    let drained = finish(cx, drain);
    let took = began.elapsed();
    (finish(cx, run), drained, took)
}

#[gpui::test]
async fn engine_live_rows_show_part_states_at_most_once_per_task_per_interval(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let world = World::new(cx, true);
    // A row left from before the store was opened by this process: gone at the engine's first
    // use of the store.
    world
        .writer()
        .transact(|tx| {
            tx.kv(LIVE_NAMESPACE)
                .put("part/l1/stale", toml::Value::String("old".to_string()))
        })
        .unwrap();

    let report = world.run(cx, world.only(&["tests"])).await;
    cx.run_until_parked();
    assert_eq!(report.results()[0].verdict, Verdict::Pass);

    let writes = world.engine.read_with(cx, |engine, _| engine.live_writes());
    assert!(writes.len() >= 2, "{writes:?}");
    // Part 1 of 3 running was written, with when it began and never how long it ran.
    assert!(writes.iter().any(|write| matches!(
        write.rows.get("tests"),
        Some(LiveRow::Running { part: 1, of: 3, kept: 0, since }) if !since.is_empty()
    )));
    // At most one write per task per `live_write_ms` (1000) on the engine's clock.
    for pair in writes.windows(2) {
        assert!(
            pair[1].at.duration_since(pair[0].at) >= std::time::Duration::from_millis(1000),
            "{writes:?}"
        );
    }
    // The last state won: the check ended with its verdict.
    let rows = stored_live(&world);
    assert_eq!(rows.keys().collect::<Vec<_>>(), ["part/l1/tests"]);
    assert!(matches!(
        &rows["part/l1/tests"],
        LiveRow::Ended {
            verdict: Verdict::Pass,
            ..
        }
    ));
    assert!(!live_keys(&world).contains(&"part/l1/stale".to_string()));
}

#[gpui::test]
async fn engine_drain_stops_a_four_part_check_releases_its_pool_and_clears_live_rows(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let clock = FakeClock::manual();
    let world = World::with_checks(cx, true, clock.clone(), DRAIN_CHECKS);
    set_kill_grace(cx, 3);
    let pool = FakePool::new("gpu", 1, clock);
    cx.update(|cx| CheckPoolsRegistry::set(Rc::new(pool.clone()), cx));

    let (report, drained, took) = drain_during_part_three(&world, cx).await;

    // Within the grace, and no workflow node: the run was a manual one.
    assert!(took < std::time::Duration::from_secs(3), "{took:?}");
    assert!(drained.is_empty());
    assert!(report.cancelled());
    assert_eq!(
        report.results()[0].verdict,
        Verdict::NoVerdict(NoVerdictReason::Cancelled)
    );
    // Parts 1 and 2 finished and stay in the unfinished record; part 3 was stopped.
    let records = world.records("suite");
    assert_eq!(records.len(), 1);
    let parts: Vec<(u32, bool)> = records[0]
        .parts
        .iter()
        .map(|part| (part.n, part.verdict.is_pass()))
        .collect();
    assert_eq!(parts, [(1, true), (2, true), (3, false)]);
    assert_eq!(world.lines("runs"), ["1", "2", "3"], "part 4 never started");
    // Every lease went back to the pool.
    pool.assert_all_released();
    assert_eq!(pool.state().released.len(), 3);
    // No live row survives the drain.
    cx.run_until_parked();
    assert!(live_keys(&world).is_empty(), "{:?}", live_keys(&world));
    // While drained nothing starts.
    assert!(world.engine.read_with(cx, |engine, _| engine.is_drained()));
    let refused = world.run(cx, world.only(&["docs"])).await;
    assert_eq!(
        refused.refusal(),
        Some(&Refusal::Draining {
            task: TASK_NAME.to_string()
        })
    );
    assert!(world.lines("order").is_empty());
}

#[gpui::test]
async fn engine_after_undrain_runs_start_again_and_resume_from_the_kept_parts(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let world = World::with_checks(cx, true, FakeClock::manual(), DRAIN_CHECKS);
    set_kill_grace(cx, 3);
    let (report, _, _) = drain_during_part_three(&world, cx).await;
    assert!(report.cancelled());

    world.engine.update(cx, |engine, cx| engine.undrain(cx));

    // A new run starts normally.
    let docs = world.run(cx, world.only(&["docs"])).await;
    assert_eq!(docs.results()[0].verdict, Verdict::Pass);
    assert_eq!(world.lines("order"), ["docs"]);

    // The next manual run of the same key resumes after the two parts that finished.
    world.forget("block-at");
    world.forget("runs");
    let resumed = world.run(cx, world.only(&["suite"])).await;
    assert_eq!(resumed.results()[0].verdict, Verdict::Pass);
    assert_eq!(world.lines("runs"), ["3", "4"], "parts 1 and 2 were kept");
    let records = world.records("suite");
    assert_eq!(records.len(), 2);
    let parts: Vec<u32> = records[1].parts.iter().map(|part| part.n).collect();
    assert_eq!(parts, [1, 2, 3, 4]);
    assert_eq!(records[1].parts[0].started, records[0].parts[0].started);
}

#[gpui::test]
async fn engine_drain_returns_the_workflow_node_of_each_run_it_stopped(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::with_checks(cx, true, FakeClock::manual(), DRAIN_CHECKS);
    set_kill_grace(cx, 3);
    let node = (
        "run-1".to_string(),
        bongos_workflow_model::NodeKey::new("checks", 1),
    );
    let request = RunChecksRequest {
        node: Some(node.clone()),
        ..world.only(&["suite"])
    };

    let (report, drained, _) = drain_request_during_part_three(&world, cx, request).await;

    assert_eq!(drained, [node]);
    assert!(report.cancelled());
}

#[gpui::test]
async fn engine_a_workflow_node_in_a_fan_out_branch_runs_in_the_branch_worktree(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let world = World::new(cx, true);
    let branch = world.root().join("branch");
    std::fs::create_dir_all(&branch).unwrap();
    init_git_repo(&branch);
    write_file(&branch, ".gitignore", "order\n");
    write_file(&branch, "src/lib.rs", "pub fn two() {}\n");
    commit_everything(&branch, "start");
    let mut key = bongos_workflow_model::NodeKey::new("verify", 1);
    key.branch = vec![("fan".to_string(), 1)];
    let request = RunChecksRequest {
        node: Some(("run-1".to_string(), key)),
        ..world.only(&["docs"])
    };

    // The branch's worktree is not there: refused, never run on the task's tree instead.
    let refused = world.run(cx, request.clone()).await;
    assert_eq!(
        refused.refusal(),
        Some(&Refusal::NoTree {
            task: TASK_NAME.to_string()
        })
    );

    *world.runs.branch.borrow_mut() = Some(branch.clone());
    let report = world.run(cx, request).await;
    assert_eq!(report.results()[0].verdict, Verdict::Pass);
    assert_eq!(
        std::fs::read_to_string(branch.join("order")).unwrap(),
        "docs\n"
    );
    assert!(world.lines("order").is_empty());
}

#[gpui::test]
async fn engine_drain_resolves_at_the_grace_on_its_clock_while_a_run_has_not_ended(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let clock = FakeClock::manual();
    let world = World::with_checks(cx, true, clock.clone(), DRAIN_CHECKS);
    // SIGKILL comes one second before the end of the grace, in real time: the part outlives
    // SIGTERM for about two seconds, so only the engine's clock can end the drain first.
    set_kill_grace(cx, 3);
    let pool = FakePool::new("gpu", 1, clock.clone());
    cx.update(|cx| CheckPoolsRegistry::set(Rc::new(pool.clone()), cx));
    world.write("ignore-term", "");
    let run = start_blocked_at_part_three(&world, cx, world.only(&["suite"])).await;

    let drain = world.engine.update(cx, |engine, cx| engine.drain(cx));
    clock.advance(std::time::Duration::from_secs(3));
    let drained = drain.await;

    // The grace won: the run is still active, and no live row is left.
    assert!(drained.is_empty());
    assert!(
        world
            .engine
            .read_with(cx, |engine, _| engine.is_running(TASK))
    );
    assert!(live_keys(&world).is_empty(), "{:?}", live_keys(&world));

    // The run ends after the SIGKILL, still writing no live row while drained.
    let report = finish(cx, run);
    cx.run_until_parked();
    assert!(report.cancelled());
    assert!(
        !world
            .engine
            .read_with(cx, |engine, _| engine.is_running(TASK))
    );
    pool.assert_all_released();
    assert!(live_keys(&world).is_empty(), "{:?}", live_keys(&world));
}

#[gpui::test]
async fn engine_an_undrain_before_the_drain_resolves_lets_new_runs_write_live_rows(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let clock = FakeClock::manual();
    let world = World::with_checks(cx, true, clock.clone(), DRAIN_CHECKS);
    let run = start_blocked_at_part_three(&world, cx, world.only(&["suite"])).await;
    // The clock stands still, so a later part's row waits for a scheduled write.
    assert!(
        world
            .engine
            .read_with(cx, |engine, _| engine.keeps_live_task(TASK))
    );

    let drain = world.engine.update(cx, |engine, cx| {
        let drain = engine.drain(cx);
        engine.undrain(cx);
        drain
    });
    let report = run.await;
    drain.await;
    cx.run_until_parked();
    assert!(report.cancelled());
    // No row of the run from before the drain is left: the stopped suite shows how it ended.
    let rows = stored_live(&world);
    assert_eq!(rows.keys().collect::<Vec<_>>(), ["part/l1/suite"]);
    assert!(
        matches!(&rows["part/l1/suite"], LiveRow::Ended { verdict, .. } if !verdict.is_pass()),
        "{rows:?}"
    );

    // A new run writes its rows again, the throttle's last write included.
    let docs = world.run(cx, world.only(&["docs"])).await;
    assert_eq!(docs.results()[0].verdict, Verdict::Pass);
    clock.advance(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    let rows = stored_live(&world);
    assert!(
        matches!(
            &rows.get("part/l1/docs"),
            Some(LiveRow::Ended {
                verdict: Verdict::Pass,
                ..
            })
        ),
        "{rows:?}"
    );
    // The task's live state is let go once its run ended and its rows were written.
    assert!(
        !world
            .engine
            .read_with(cx, |engine, _| engine.keeps_live_task(TASK))
    );
}

// The flaky registry through `execute`: a real check script run by the engine, its reruns
// inside the same run of the task. The cancel below waits for the rerun's marker file through
// `when_blocked`, the harness's way of seeing a real process reach a point.

/// `suite` writes a result file and holds a slot of the pool `gpu` while it runs.
const FLAKY_CHECKS: &str = "
[[checks.check]]
name = \"suite\"
run = \"checks/flaky-log\"
result_file = true
needs = [\"gpu\"]
";

/// Registers `billing::retry` of `suite`.
const FLAKY_REGISTRY: &str = "version = 1

[registry]
queue = \"fixes\"

[[test]]
check = \"suite\"
key = \"billing::retry\"
";

/// The whole run fails `billing::retry`. Run alone (with items) it passes, fails when
/// `scope-regress` exists in the tree, and blocks until stopped when `block-at` exists. Logs its
/// scope to `scope-log`. Every file it reads or writes in the tree is ignored there.
const FLAKY_SCRIPT: &str = "#!/bin/sh
echo \"${BONGOS_CHECK_SCOPE-unset}\" >> scope-log
if [ \"${BONGOS_CHECK_SCOPE-}\" = items ]; then
    if [ -f block-at ]; then
        touch blocked-1
        sleep 60
    fi
    if [ -f scope-regress ]; then
        printf '{\"summary\":\"1 failed\",\"failing\":[\"billing::retry\"]}' > \"$BONGOS_CHECK_RESULT\"
        exit 1
    fi
    printf '{\"summary\":\"1 passed\"}' > \"$BONGOS_CHECK_RESULT\"
    exit 0
fi
printf '{\"summary\":\"1 failed\",\"failing\":[\"billing::retry\"]}' > \"$BONGOS_CHECK_RESULT\"
exit 1
";

/// A world whose task runs [`FLAKY_CHECKS`] with [`FLAKY_REGISTRY`] committed on master (so at
/// the pin), `task_checks.flaky_registry` on, scratch trees under the world's folder, and the
/// pool `gpu` of one slot.
pub(crate) fn flaky_world(cx: &mut TestAppContext) -> (World, FakePool) {
    let clock = FakeClock::manual();
    let world = World::with_checks(cx, true, clock.clone(), FLAKY_CHECKS);
    let repository = world.repo.location().repository.clone();
    let checks = repository.join("definitions/checks");
    std::fs::write(checks.join("flaky.toml"), FLAKY_REGISTRY).unwrap();
    let script = checks.join("flaky-log");
    std::fs::write(&script, FLAKY_SCRIPT).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    commit_everything(&repository, "add the flaky registry");
    let scratch = world.root().join("scratch");
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let checks = content.task_checks.get_or_insert_default();
                checks.flaky_registry = Some(true);
                checks.scratch_dir = Some(scratch.to_string_lossy().into_owned());
            });
        });
    });
    let pool = FakePool::new("gpu", 1, clock);
    cx.update(|cx| CheckPoolsRegistry::set(Rc::new(pool.clone()), cx));
    (world, pool)
}

/// The record of `suite` the whole run wrote (not a rerun).
fn whole_run(world: &World) -> EvidenceRecord {
    let mut whole: Vec<EvidenceRecord> = world
        .records("suite")
        .into_iter()
        .filter(|record| record.variant.params.is_none())
        .collect();
    assert_eq!(whole.len(), 1, "{whole:?}");
    whole.remove(0)
}

/// The `suite` row of the task's Checks section.
fn suite_row(world: &World, cx: &mut TestAppContext) -> bongos_checks_model::section::SectionRow {
    let status = world
        .engine
        .read_with(cx, |engine, cx| engine.status(TASK, cx))
        .expect("the task is known");
    status
        .section
        .rows
        .into_iter()
        .find(|row| row.id == "suite")
        .unwrap_or_else(|| panic!("no suite row"))
}

/// Nothing a rerun lent or made is left: every pool slot went back, once each, no scratch tree
/// and no evidence file remains, and the task's run is over.
fn assert_reruns_left_nothing(world: &World, cx: &mut TestAppContext, pool: &FakePool) {
    pool.assert_all_released();
    let scratch = world.root().join("scratch");
    let left: Vec<_> = std::fs::read_dir(&scratch)
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "{left:?}");
    let evidence: Vec<_> = std::fs::read_dir(&world.output)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with("evidence-"))
                })
                .collect()
        })
        .unwrap_or_default();
    assert!(evidence.is_empty(), "{evidence:?}");
    assert!(
        !world
            .engine
            .read_with(cx, |engine, _| engine.is_running(TASK))
    );
}

#[gpui::test]
async fn engine_a_registered_flake_is_rerun_inside_the_run_and_the_row_is_satisfied(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (world, pool) = flaky_world(cx);

    let report = world.run(cx, world.only(&["suite"])).await;
    cx.run_until_parked();

    // The run reports the whole run's fail: the verdict stays a fail.
    assert_eq!(names(&report), ["suite"]);
    assert_eq!(report.results()[0].verdict, Verdict::Fail);
    assert!(!report.cancelled());
    let failed = whole_run(&world);
    assert_eq!(report.results()[0].record_id.as_ref(), Some(&failed.id));
    assert_eq!(failed.failing, ["billing::retry"]);
    // The whole run, then three reruns of the test alone, all inside this one run of the task:
    // one check finished, and four records, each rerun on the same tree.
    assert_eq!(
        world.lines("scope-log"),
        ["unset", "items", "items", "items"]
    );
    assert_eq!(world.finished(), [("suite".to_string(), Verdict::Fail)]);
    let records = world.records("suite");
    assert_eq!(records.len(), 4);
    let reruns: Vec<&EvidenceRecord> = records
        .iter()
        .filter(|record| record.variant.params.is_some())
        .collect();
    assert_eq!(reruns.len(), 3);
    for rerun in &reruns {
        assert_eq!(rerun.verdict, Verdict::Pass);
        assert_eq!(rerun.tree_key, failed.tree_key);
        assert_eq!(rerun.started_by, failed.started_by);
        assert_eq!(
            rerun.variant.params.as_ref().unwrap().items,
            ["billing::retry"]
        );
    }
    // The outcome is on the failed record and clears its failing test.
    let outcome = failed.flaky.clone().expect("the outcome is on the record");
    assert!(outcome.clears(&failed.failing), "{outcome:?}");
    assert!(matches!(
        &outcome.tests[0].verdict,
        bongos_checks_model::flaky::TestVerdict::Known { reruns } if reruns.len() == 3
    ));
    // The row is satisfied with the flaky note.
    let row = suite_row(&world, cx);
    assert!(row.text.contains("flaky"), "{row:?}");
    assert_eq!(
        row.tone,
        bongos_checks_model::section::Tone::Success,
        "{row:?}"
    );
    // One slot for the whole run and one for each rerun, each let go.
    assert_eq!(pool.state().released.len(), 4);
    assert_reruns_left_nothing(&world, cx, &pool);
}

#[gpui::test]
async fn engine_a_registered_test_failing_alone_leaves_the_row_failing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (world, pool) = flaky_world(cx);
    world.write("scope-regress", "");

    let report = world.run(cx, world.only(&["suite"])).await;
    cx.run_until_parked();

    assert_eq!(report.results()[0].verdict, Verdict::Fail);
    // Decided at the first rerun: it failed alone, so it is not rerun further.
    assert_eq!(world.lines("scope-log"), ["unset", "items"]);
    let failed = whole_run(&world);
    let outcome = failed.flaky.clone().expect("the outcome is on the record");
    assert!(matches!(
        &outcome.tests[0].verdict,
        bongos_checks_model::flaky::TestVerdict::Regression { .. }
    ));
    assert!(!outcome.clears(&failed.failing));
    let row = suite_row(&world, cx);
    assert_eq!(
        row.tone,
        bongos_checks_model::section::Tone::Error,
        "{row:?}"
    );
    assert_eq!(world.finished(), [("suite".to_string(), Verdict::Fail)]);
    assert_eq!(pool.state().released.len(), 2);
    assert_reruns_left_nothing(&world, cx, &pool);
}

#[gpui::test]
async fn engine_a_cancel_mid_rerun_leaves_the_fail_and_the_next_run_classifies_it(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (world, pool) = flaky_world(cx);
    world.write("block-at", "");
    let blocked = when_blocked(&world, 1);

    let run = world.run(cx, world.only(&["suite"]));
    blocked.await.unwrap();
    assert!(world.engine.update(cx, |engine, _| engine.cancel(TASK)));
    let report = finish(cx, run);
    cx.run_until_parked();

    // Stopped while classifying: the run ends cancelled, the fail keeps no outcome and counts
    // as failing.
    assert!(report.cancelled());
    assert_eq!(report.results()[0].verdict, Verdict::Fail);
    let failed = whole_run(&world);
    assert_eq!(failed.flaky, None);
    assert_eq!(
        suite_row(&world, cx).tone,
        bongos_checks_model::section::Tone::Error
    );
    assert_eq!(world.lines("scope-log"), ["unset", "items"]);
    assert_reruns_left_nothing(&world, cx, &pool);

    // The next run finds the same finished fail (it is not run again) and classifies it.
    world.forget("block-at");
    world.forget("scope-log");
    let again = world.run(cx, world.only(&["suite"])).await;
    cx.run_until_parked();

    assert_eq!(again.results()[0].record_id.as_ref(), Some(&failed.id));
    assert_eq!(
        world.lines("scope-log"),
        ["items", "items", "items"],
        "only the reruns ran"
    );
    let failed = whole_run(&world);
    assert!(
        failed
            .flaky
            .as_ref()
            .is_some_and(|outcome| outcome.clears(&failed.failing)),
        "{:?}",
        failed.flaky
    );
    assert!(suite_row(&world, cx).text.contains("flaky"));
    assert_reruns_left_nothing(&world, cx, &pool);
}

/// A fix queue that records each sighting filed and each watcher, and refuses every call, so no
/// registry change follows a filing.
#[derive(Clone, Default)]
pub(crate) struct RecordingQueue {
    filed: Rc<RefCell<Vec<String>>>,
    watchers: Rc<Cell<u32>>,
}

impl RecordingQueue {
    pub(crate) fn filed(&self) -> Vec<String> {
        self.filed.borrow().clone()
    }
}

impl crate::flaky_seams::FlakyQueue for RecordingQueue {
    fn file(
        &self,
        _queue: &str,
        sighting: &crate::flaky_seams::Sighting,
    ) -> Task<Result<crate::flaky_seams::ItemRef, String>> {
        self.filed.borrow_mut().push(sighting.key.clone());
        Task::ready(Err(crate::flaky_seams::NO_QUEUE.to_string()))
    }

    fn item(&self, _queue: &str, _id: &str) -> Task<Result<crate::flaky_seams::ItemRef, String>> {
        Task::ready(Err(crate::flaky_seams::NO_QUEUE.to_string()))
    }

    fn note(
        &self,
        _queue: &str,
        _id: &str,
        _note: &str,
    ) -> Task<Result<crate::flaky_seams::ItemRef, String>> {
        Task::ready(Err(crate::flaky_seams::NO_QUEUE.to_string()))
    }

    fn reopen_counted(
        &self,
        _queue: &str,
        _id: &str,
        _why: &str,
    ) -> Task<Result<crate::flaky_seams::ItemRef, String>> {
        Task::ready(Err(crate::flaky_seams::NO_QUEUE.to_string()))
    }

    fn close(
        &self,
        _queue: &str,
        _id: &str,
        _why: &str,
    ) -> Task<Result<crate::flaky_seams::ItemRef, String>> {
        Task::ready(Err(crate::flaky_seams::NO_QUEUE.to_string()))
    }

    fn done_items(
        &self,
        _queue: &str,
    ) -> Task<Result<Vec<(crate::flaky_seams::ItemRef, String)>, String>> {
        Task::ready(Err(crate::flaky_seams::NO_QUEUE.to_string()))
    }

    fn changed(&self, _callback: Box<dyn Fn(&mut gpui::App)>) {
        self.watchers.set(self.watchers.get() + 1);
    }
}

pub(crate) const OTHER: &str = "billing::other";

/// Installs a [`RecordingQueue`] and writes a pending sighting of `billing::other`, which an
/// earlier filing left.
fn owed_world(cx: &mut TestAppContext, world: &World) -> RecordingQueue {
    owed_in(cx, &world.writer())
}

/// [`owed_world`] with the pending sighting written through `writer`.
pub(crate) fn owed_in(cx: &mut TestAppContext, writer: &StateWriter) -> RecordingQueue {
    let queue = RecordingQueue::default();
    cx.update(|cx| crate::flaky_seams::FlakyQueueRegistry::set(Rc::new(queue.clone()), cx));
    let row = crate::flaky_state::PendingRow {
        kind: crate::flaky_file::SIGHTING.to_string(),
        check: "suite".to_string(),
        key: OTHER.to_string(),
        group: None,
        task: TASK.to_string(),
        run: None,
        run_name: None,
        evidence: "earlier".to_string(),
        earlier: Vec::new(),
        earlier_labels: Default::default(),
        first_time: false,
        note: None,
        queue: Some("fixes".to_string()),
        error: None,
        item: None,
        sent: None,
    };
    let signature = bongos_checks_model::flaky::signature("suite", OTHER);
    writer
        .transact(|tx| crate::flaky_state::put_pending(tx, &signature, &row))
        .unwrap();
    queue
}

/// The keys of the pending filings, in order.
fn pending_keys(world: &World) -> Vec<String> {
    world
        .writer()
        .read(crate::flaky_state::scan_pending)
        .unwrap()
        .into_iter()
        .map(|(_, row)| row.key)
        .collect()
}

#[gpui::test]
async fn engine_flaky_filing_on_files_each_flake_and_retries_what_is_owed(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (world, pool) = flaky_world(cx);
    let queue = owed_world(cx, &world);

    world.run(cx, world.only(&["suite"])).await;
    settle_until(
        cx,
        "the run's flake and the earlier filing are filed",
        || {
            let filed = queue.filed();
            filed.iter().any(|key| key == "billing::retry") && filed.iter().any(|key| key == OTHER)
        },
    );

    // The run's flake is filed, and the earlier filing is retried after the run.
    let filed = queue.filed();
    assert!(filed.iter().any(|key| key == "billing::retry"), "{filed:?}");
    assert!(filed.iter().any(|key| key == OTHER), "{filed:?}");
    // The queue refused both: both stay owed.
    let mut keys = pending_keys(&world);
    keys.sort();
    assert_eq!(keys, [OTHER, "billing::retry"]);
    assert_eq!(queue.watchers.get(), 0);

    // Taking the project's writer retries what is owed and watches the queue from then on.
    let before = queue.filed().len();
    world
        .engine
        .update(cx, |engine, cx| engine.follow_project(&world.repo, cx));
    settle_until(cx, "both owed filings are retried", || {
        queue.filed().len() >= before + 2
    });
    assert_eq!(queue.watchers.get(), 1);
    assert_eq!(queue.filed().len(), before + 2, "{:?}", queue.filed());
    assert_reruns_left_nothing(&world, cx, &pool);
}

#[gpui::test]
async fn engine_flaky_filing_off_files_and_retries_nothing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (world, _pool) = flaky_world(cx);
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.task_checks.get_or_insert_default().flaky_registry = Some(false);
            });
        });
    });
    let queue = owed_world(cx, &world);

    let report = world.run(cx, world.only(&["suite"])).await;
    world
        .engine
        .update(cx, |engine, cx| engine.follow_project(&world.repo, cx));
    cx.run_until_parked();

    assert_eq!(report.results()[0].verdict, Verdict::Fail);
    assert_eq!(whole_run(&world).flaky, None);
    assert!(queue.filed().is_empty(), "{:?}", queue.filed());
    assert_eq!(queue.watchers.get(), 0);
    assert_eq!(pending_keys(&world), [OTHER]);
}

/// The text of the status row of `check`.
fn row_text(world: &World, cx: &mut TestAppContext, check: &str) -> String {
    let status = world
        .engine
        .read_with(cx, |engine, cx| engine.status(TASK, cx))
        .expect("the task is known");
    status
        .section
        .rows
        .iter()
        .find(|row| row.id == check)
        .unwrap_or_else(|| panic!("a row for {check}"))
        .text
        .clone()
}

#[gpui::test]
async fn refresh_current_marks_edited_tree_stale(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new(cx, true);
    let report = world.run(cx, world.only(&["docs"])).await;
    assert_eq!(report.results()[0].verdict, Verdict::Pass);
    assert!(
        !row_text(&world, cx, "docs").contains("stale"),
        "fresh after the run: {}",
        row_text(&world, cx, "docs")
    );

    world.write("src/lib.rs", "pub fn two() {}\n");
    world
        .engine
        .update(cx, |engine, cx| engine.refresh_current(TASK, cx))
        .await;

    assert!(
        row_text(&world, cx, "docs").contains("stale"),
        "stale after the edit: {}",
        row_text(&world, cx, "docs")
    );
}

#[gpui::test]
async fn refresh_current_revert_makes_pass_fresh_again(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new(cx, true);
    let report = world.run(cx, world.only(&["docs"])).await;
    assert_eq!(report.results()[0].verdict, Verdict::Pass);

    world.write("src/lib.rs", "pub fn two() {}\n");
    world
        .engine
        .update(cx, |engine, cx| engine.refresh_current(TASK, cx))
        .await;
    assert!(
        row_text(&world, cx, "docs").contains("stale"),
        "stale after the edit: {}",
        row_text(&world, cx, "docs")
    );

    world.write("src/lib.rs", "pub fn one() {}\n");
    world
        .engine
        .update(cx, |engine, cx| engine.refresh_current(TASK, cx))
        .await;
    assert!(
        !row_text(&world, cx, "docs").contains("stale"),
        "fresh after the revert: {}",
        row_text(&world, cx, "docs")
    );
}
