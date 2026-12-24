//! Maintenance hooks over feature 48's dispatcher (the lane bench of the job pool tests), with a
//! fake host and a fake runner whose processes the test finishes. Nothing sleeps: time is the
//! scheduler's, and a hook ends when the test says so.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use bongos_engine_host::WriterParticipant as _;
use bongos_lanes::{JobEngine as _, JobHooks, LaneTarget};
use bongos_lanes_model::{Author, EnvEdit, LaneId, LaneState, TaskId, WaitReason, parse_accepting};
use bongos_pools_model::{Level, PoolKind};
use bongos_project_repo::{RepoEvent, StateWriter};
use bongos_workflow::lifecycle::RefusalKind;
use bongos_workflow::{Refusal, RunStatus};
use futures::FutureExt as _;
use futures::channel::{mpsc, oneshot};
use gpui::{App, Task, TestAppContext};
use tempfile::TempDir;

use crate::broker_tests::{Project, World, ask, lease, need, pool, watch};
use crate::hooks::{
    AFTER_JOB, Definitions, HOOKS_NAMESPACE, HookConfig, HookDecl, HookExit, HookHost, HookLaunch,
    HookOutcome, HookPoints, HookRecord, HookRunner, Hooks, HooksParts, PoolsProfileSource,
    Started, Surroundings, format_timeout, hook_decls, hook_env, record_key,
};
use crate::lanes_tests::LaneBench;
use crate::participant::{CommitPin, CommitTexts, OnCommit, ReadCommit, redeclare_on_new_commits};
use crate::store::PoolStore as _;
use crate::store_test_support::host;
use crate::{
    JobPools, LANE_TABLE_KEYS, PoolsEvent, PoolsForChecks, PoolsParticipant, PoolsSettings,
    ReleaseWhy,
};

/// The id of the project of the record and log tests: its first 12 hex digits name its logs.
const HEX_PROJECT: &str = "0a1b2c3d4e5f6a7b";
const HEX_DIR: &str = "0a1b2c3d4e5f";

/// A lane table of `count` build lanes whose binding declares `hooks` (one line each).
fn table(count: u32, hooks: &[&str]) -> String {
    format!(
        "schema = 1\n[[kind]]\nname = \"build\"\ncount = {count}\n[kind.binding]\n[kind.binding.hooks]\n{}\n",
        hooks.join("\n")
    )
}

fn before(extra: &str) -> String {
    format!("before_job = {{ run = \"lanes/hooks/pre\"{extra} }}")
}

/// The files of one project in the fake host.
struct ProjectFiles {
    writer: Option<Arc<StateWriter>>,
}

struct FakeHost {
    root: PathBuf,
    tables: Rc<RefCell<BTreeMap<String, String>>>,
    projects: RefCell<BTreeMap<String, ProjectFiles>>,
    surroundings: RefCell<Surroundings>,
    tail: Cell<usize>,
    clock: Cell<u32>,
    /// The commits definitions were asked at.
    asked: RefCell<Vec<Option<String>>>,
}

impl FakeHost {
    fn definitions_dir(&self, project: &str) -> PathBuf {
        self.root.join(project).join("definitions")
    }

    fn files(&self, project: &str) -> PathBuf {
        self.root.join(project).join("files")
    }

    fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }

    fn write_script(&self, project: &str, run: &str) -> PathBuf {
        let path = self.definitions_dir(project).join(run);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "pass\n").unwrap();
        path
    }
}

impl HookHost for FakeHost {
    fn definitions(
        &self,
        project: &str,
        commit: Option<&str>,
        _cx: &mut App,
    ) -> Task<Result<Option<Rc<Definitions>>, String>> {
        self.asked.borrow_mut().push(commit.map(str::to_string));
        let lanes_toml = self.tables.borrow().get(project).cloned();
        Task::ready(Ok(Some(Rc::new(Definitions {
            lanes_toml,
            dir: self.definitions_dir(project),
            keep: None,
        }))))
    }

    fn surroundings(
        &self,
        _project: &str,
        _lane: &LaneId,
        _lanes_toml: &str,
        _cx: &App,
    ) -> Surroundings {
        self.surroundings.borrow().clone()
    }

    fn effective_lanes(
        &self,
        project: &str,
        lanes_toml: Option<&str>,
        _cx: &App,
    ) -> Option<Vec<LaneId>> {
        let table = parse_accepting(lanes_toml?, &LANE_TABLE_KEYS).ok()?;
        Some(bongos_lanes::table_lane_ids(
            &table,
            project,
            None,
            &bongos_lanes::EngineScope::default(),
        ))
    }

    fn files_dir(&self, project: &str) -> Option<PathBuf> {
        Some(self.files(project))
    }

    fn logs_dir(&self) -> PathBuf {
        self.logs()
    }

    fn writer(&self, project: &str, _cx: &App) -> Option<Arc<StateWriter>> {
        self.projects.borrow().get(project)?.writer.clone()
    }

    fn config(&self, _cx: &App) -> HookConfig {
        HookConfig {
            timeout: Duration::from_secs(900),
            output_tail_bytes: self.tail.get(),
        }
    }

    fn now(&self) -> String {
        self.clock.set(self.clock.get() + 1);
        format!("t{}", self.clock.get())
    }
}

/// One process of the fake runner.
struct Process {
    launch: HookLaunch,
    sender: Option<oneshot::Sender<HookExit>>,
    /// Its guard was dropped before it ended: it was stopped.
    stopped: bool,
    /// What it has written so far.
    partial: String,
}

#[derive(Default)]
struct FakeRunner {
    processes: Rc<RefCell<Vec<Process>>>,
    /// The next start fails with this.
    refuse: RefCell<Option<String>>,
}

struct StopGuard {
    index: usize,
    processes: Rc<RefCell<Vec<Process>>>,
}

impl Drop for StopGuard {
    fn drop(&mut self) {
        let mut processes = self.processes.borrow_mut();
        let process = &mut processes[self.index];
        if process.sender.is_some() {
            process.stopped = true;
        }
    }
}

impl HookRunner for FakeRunner {
    fn start(&self, launch: HookLaunch, _cx: &mut App) -> Result<Started, String> {
        if let Some(message) = self.refuse.borrow_mut().take() {
            return Err(message);
        }
        let (sender, receiver) = oneshot::channel();
        let mut processes = self.processes.borrow_mut();
        let index = processes.len();
        processes.push(Process {
            launch,
            sender: Some(sender),
            stopped: false,
            partial: String::new(),
        });
        let written = self.processes.clone();
        Ok(Started {
            process: None,
            done: receiver,
            partial_output: Box::new(move || written.borrow()[index].partial.clone()),
            guard: Box::new(StopGuard {
                index,
                processes: self.processes.clone(),
            }),
        })
    }
}

impl FakeRunner {
    fn count(&self) -> usize {
        self.processes.borrow().len()
    }

    fn launch(&self, index: usize) -> HookLaunch {
        self.processes.borrow()[index].launch.clone()
    }

    fn stopped(&self, index: usize) -> bool {
        self.processes.borrow()[index].stopped
    }

    /// The process of launch `index` has written `text` so far.
    fn write_partial(&self, index: usize, text: &str) {
        self.processes.borrow_mut()[index].partial = text.to_string();
    }

    /// The process of launch `index` ends with `exit`.
    fn end(&self, index: usize, exit: HookExit) {
        let sender = self.processes.borrow_mut()[index].sender.take();
        sender.expect("the process already ended").send(exit).ok();
    }
}

fn succeeded(output: &str) -> HookExit {
    HookExit {
        exit: Some(0),
        failure: None,
        output: output.to_string(),
    }
}

fn failed(code: i32, output: &str) -> HookExit {
    HookExit {
        exit: Some(code),
        failure: Some(format!("exit code {code}")),
        output: output.to_string(),
    }
}

/// Everything a test needs: the hooks over a fake host and runner, installed as the job pools.
struct Bench {
    _root: TempDir,
    host: Rc<FakeHost>,
    runner: Rc<FakeRunner>,
    hooks: Hooks,
    jobs: JobPools,
    brokers: Rc<PoolsForChecks>,
}

impl Bench {
    fn new(cx: &mut TestAppContext) -> Bench {
        let root = TempDir::new().unwrap();
        let tables: Rc<RefCell<BTreeMap<String, String>>> = Rc::default();
        let host = Rc::new(FakeHost {
            root: root.path().to_path_buf(),
            tables: tables.clone(),
            projects: RefCell::default(),
            surroundings: RefCell::default(),
            tail: Cell::new(16 * 1024),
            clock: Cell::new(0),
            asked: RefCell::default(),
        });
        let runner = Rc::new(FakeRunner::default());
        let brokers = PoolsForChecks::new();
        let hooks = Hooks::new(HooksParts {
            host: host.clone(),
            runner: runner.clone(),
            brokers: brokers.clone(),
            background: cx.background_executor.clone(),
        });
        let jobs = JobPools::new(
            brokers.clone(),
            Rc::new(move |project, _commit, _cx| {
                Task::ready(Ok(tables.borrow().get(project).cloned()))
            }),
            cx.foreground_executor().clone(),
        );
        hooks.plug_into(&jobs);
        cx.update(|cx| jobs.install(cx));
        Bench {
            _root: root,
            host,
            runner,
            hooks,
            jobs,
            brokers,
        }
    }

    /// A project whose lane table is `table`, with a lane bench working on `tasks`.
    fn project(&self, id: &str, table: &str, tasks: &[&str]) -> LaneBench {
        self.host
            .tables
            .borrow_mut()
            .insert(id.to_string(), table.to_string());
        let bench = LaneBench::new(id, table, tasks);
        self.host.projects.borrow_mut().insert(
            id.to_string(),
            ProjectFiles {
                writer: Some(bench.writer.clone()),
            },
        );
        self.host.write_script(id, "lanes/hooks/pre");
        self.host.write_script(id, "lanes/hooks/post");
        self.host.write_script(id, "lanes/hooks/tick");
        bench
    }

    /// A broker of project `id` with a mutex pool `lock`.
    fn pools(&self, world: &World, cx: &mut TestAppContext, id: &str) -> Project {
        let project = world.project(
            cx,
            id,
            host(1),
            vec![pool("lock", PoolKind::Mutex, 1)],
            vec![],
        );
        self.brokers.insert(project.broker.clone());
        project
    }
}

fn records(bench: &LaneBench) -> BTreeMap<String, HookRecord> {
    bench
        .writer
        .read(|read| read.kv(HOOKS_NAMESPACE).scan(""))
        .unwrap()
        .into_iter()
        .map(|(key, value)| (key, value.try_into().unwrap()))
        .collect()
}

/// The run of the job the lane holds now.
fn job_run(bench: &LaneBench) -> String {
    bench.lane(1).job.expect("the lane holds a job").run_id
}

fn lock_holders(project: &Project) -> Vec<(String, Level)> {
    let (table, _) = project.broker.tables();
    table.pools["lock"]
        .holds
        .iter()
        .map(|hold| {
            (
                hold.holder.path.owner.0.clone(),
                hold.holder.path.level.clone(),
            )
        })
        .collect()
}

fn lock_waiters(project: &Project) -> usize {
    project.broker.tables().0.pools["lock"].waiters.len()
}

fn released_count(project: &Project, pool: &str) -> usize {
    project
        .events
        .borrow()
        .iter()
        .filter(|event| {
            matches!(
                event,
                PoolsEvent::Released { pool: released, why: ReleaseWhy::Released, .. } if released == pool
            )
        })
        .count()
}

fn build_1() -> LaneId {
    LaneId::new("build", 1)
}

/// What a profile answers: a script for every point asked, and the points asked.
struct Profile {
    script: PathBuf,
    asked: RefCell<Vec<String>>,
}

impl PoolsProfileSource for Profile {
    fn hook_script(&self, _project: &str, _lane: &LaneId, point: &str) -> Option<PathBuf> {
        self.asked.borrow_mut().push(point.to_string());
        Some(self.script.clone())
    }
}

fn executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::write(path, "pass\n").unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

// A machine's script for a declared point runs in place of the declaration's, from its absolute
// path as it is; a point the binding does not declare is never asked of the profile.
#[gpui::test]
async fn a_profile_script_replaces_the_declared_one_and_is_asked_only_for_declared_points(
    cx: &mut TestAppContext,
) {
    let bench = Bench::new(cx);
    let lanes = bench.project("p", &table(1, &[&before("")]), &["a"]);
    let machine = TempDir::new().unwrap();
    let script = machine.path().join("my-preflight");
    executable(&script);
    let profile = Rc::new(Profile {
        script: script.clone(),
        asked: RefCell::default(),
    });
    bench.hooks.set_profile(profile.clone());
    cx.update(|cx| HookPoints::register("cleanup", cx));

    let _started = lanes.start(cx).await;
    assert_eq!(bench.runner.count(), 1);
    assert_eq!(bench.runner.launch(0).script, script);
    bench.runner.end(0, succeeded(""));
    cx.run_until_parked();
    assert_eq!(lanes.engine.job_tasks(), ["a"]);

    // The job ends, and an undeclared point is run by another feature: nothing runs, nothing is
    // asked.
    lanes.finish("a", cx);
    let outcome = cx.update(|cx| bench.hooks.run("p", &build_1(), "cleanup", cx));
    assert_eq!(outcome.await, HookOutcome::NotDeclared);
    assert_eq!(bench.runner.count(), 1);
    assert_eq!(*profile.asked.borrow(), ["before_job"]);
}

// A profile registered for the machine, with none set on the hooks, gives the script.
#[gpui::test]
async fn a_registered_profile_gives_the_hook_script(cx: &mut TestAppContext) {
    let bench = Bench::new(cx);
    let lanes = bench.project("p", &table(1, &[&before("")]), &["a"]);
    let machine = TempDir::new().unwrap();
    let script = machine.path().join("my-preflight");
    executable(&script);
    let profile = Rc::new(Profile {
        script: script.clone(),
        asked: RefCell::default(),
    });
    cx.update(|cx| crate::PoolsProfiles::register(profile.clone(), cx));

    let _started = lanes.start(cx).await;
    assert_eq!(bench.runner.count(), 1);
    assert_eq!(bench.runner.launch(0).script, script);
    assert_eq!(*profile.asked.borrow(), ["before_job"]);
}

// A profile path that is missing fails a before-job hook like a non-zero exit: the job does not
// start and the lane waits naming the path.
#[gpui::test]
async fn a_missing_profile_script_fails_the_before_hook(cx: &mut TestAppContext) {
    let bench = Bench::new(cx);
    let lanes = bench.project("p", &table(1, &[&before("")]), &["a"]);
    let machine = TempDir::new().unwrap();
    let script = machine.path().join("gone");
    bench.hooks.set_profile(Rc::new(Profile {
        script: script.clone(),
        asked: RefCell::default(),
    }));

    let _started = lanes.start(cx).await;

    assert_eq!(bench.runner.count(), 0);
    assert!(lanes.engine.job_tasks().is_empty());
    assert_eq!(lanes.lane(1).state, LaneState::Waiting);
    assert_eq!(
        lanes.lane(1).reason,
        Some(WaitReason::Hook {
            point: "before_job".to_string(),
            message: format!("hook script {} not found", script.display()),
        })
    );
}

#[gpui::test]
async fn a_profile_script_that_is_not_executable_fails_the_before_hook(cx: &mut TestAppContext) {
    let bench = Bench::new(cx);
    let lanes = bench.project("p", &table(1, &[&before("")]), &["a"]);
    let machine = TempDir::new().unwrap();
    let script = machine.path().join("plain");
    std::fs::write(&script, "pass\n").unwrap();
    bench.hooks.set_profile(Rc::new(Profile {
        script: script.clone(),
        asked: RefCell::default(),
    }));

    let _started = lanes.start(cx).await;

    assert_eq!(bench.runner.count(), 0);
    assert_eq!(
        lanes.lane(1).reason,
        Some(WaitReason::Hook {
            point: "before_job".to_string(),
            message: format!("hook script {} is not executable", script.display()),
        })
    );
}

// A before-job hook that fails: the job does not start, the leaf stays with its owner, and the
// lane waits with what the hook printed.
#[gpui::test]
async fn a_failing_before_hook_keeps_the_job_from_starting(cx: &mut TestAppContext) {
    let bench = Bench::new(cx);
    let lanes = bench.project("p", &table(1, &[&before("")]), &["a"]);

    let _started = lanes.start(cx).await;
    assert_eq!(bench.runner.count(), 1);
    assert!(lanes.engine.job_tasks().is_empty());
    let launch = bench.runner.launch(0);
    assert_eq!(launch.point, "before_job");
    assert_eq!(launch.lane, build_1());
    assert_eq!(
        launch.script,
        bench.host.definitions_dir("p").join("lanes/hooks/pre")
    );
    bench.runner.end(0, failed(3, "checking\ndisk is full\n"));
    cx.run_until_parked();

    assert!(lanes.engine.job_tasks().is_empty());
    let lane = lanes.lane(1);
    assert_eq!(lane.state, LaneState::Waiting);
    assert_eq!(lane.job, None);
    assert_eq!(
        lane.reason,
        Some(WaitReason::Hook {
            point: "before_job".to_string(),
            message: "exit code 3\nchecking\ndisk is full".to_string(),
        })
    );
    let owner = &lanes.state().owners[&TaskId::new("a")];
    assert_eq!(owner.lane, Some(build_1()));
    assert!(bench.jobs.held_jobs().is_empty());
    assert!(bench.hooks.hooked_jobs().is_empty());
    assert_eq!(bench.hooks.running("p", &build_1()), 0);
    let record = &records(&lanes)["build-1/before_job"];
    assert_eq!(record.exit, Some(3));
    assert!(!record.timed_out);
}

// A hook that is not declared runs nothing, and a point nobody registered is refused.
#[gpui::test]
async fn a_binding_with_no_hooks_runs_nothing(cx: &mut TestAppContext) {
    let bench = Bench::new(cx);
    let lanes = bench.project(
        "p",
        "schema = 1\n[[kind]]\nname = \"build\"\ncount = 1\n[kind.binding]\n",
        &["a"],
    );
    let _started = lanes.start(cx).await;
    assert_eq!(lanes.engine.job_tasks(), ["a"]);
    lanes.finish("a", cx);
    assert_eq!(bench.runner.count(), 0);
    assert!(records(&lanes).is_empty());
    let known = cx.update(|cx| bench.hooks.run("p", &build_1(), "before_job", cx));
    assert_eq!(known.await, HookOutcome::NotDeclared);
    let unknown = cx.update(|cx| {
        bench
            .hooks
            .run("p", &build_1(), "nobody-registered-this", cx)
    });
    assert!(matches!(unknown.await, HookOutcome::Failed(_)));
    assert_eq!(bench.runner.count(), 0);
}

// An after-job hook that fails: logged and recorded, the succeeded job stays succeeded, and the
// lane goes on.
#[gpui::test]
async fn a_failing_after_hook_leaves_the_job_succeeded(cx: &mut TestAppContext) {
    let bench = Bench::new(cx);
    let lanes = bench.project(
        "p",
        &table(1, &["after_job = { run = \"lanes/hooks/post\" }"]),
        &["a", "b"],
    );
    let _started = lanes.start(cx).await;
    assert_eq!(lanes.engine.job_tasks(), ["a"]);
    assert_eq!(bench.runner.count(), 0);
    let run = lanes.run_of("a");

    lanes.finish("a", cx);
    assert_eq!(bench.runner.count(), 1);
    let launch = bench.runner.launch(0);
    assert_eq!(launch.point, AFTER_JOB);
    assert_eq!(launch.owner, run);
    // The lane is not evaluated again until the hook ends.
    assert_eq!(lanes.engine.job_tasks(), ["a"]);
    bench.runner.end(0, failed(1, "cleanup failed"));
    cx.run_until_parked();

    assert_eq!(lanes.engine.run_status(&run), Some(RunStatus::Succeeded));
    assert_eq!(lanes.lane(1).jobs_done, 1);
    assert!(!matches!(
        lanes.lane(1).reason,
        Some(WaitReason::Hook { .. })
    ));
    assert_eq!(lanes.engine.job_tasks(), ["a", "b"]);
    let record = &records(&lanes)["build-1/after_job"];
    assert_eq!(record.exit, Some(1));
    assert!(record.output_tail.contains("cleanup failed"));
}

// A job the run engine refuses to start: its before-job hook ran, so its timer and its record
// of hooks end with it; the after-job hook runs only when the run itself ended.
#[gpui::test]
async fn a_refused_start_ends_the_jobs_hooks_without_the_after_hook(cx: &mut TestAppContext) {
    let bench = Bench::new(cx);
    let lanes = bench.project(
        "p",
        &table(
            1,
            &[
                &before(""),
                "during_job = { run = \"lanes/hooks/tick\", every = \"1m\" }",
                "after_job = { run = \"lanes/hooks/post\" }",
            ],
        ),
        &["a"],
    );
    *lanes.engine.refuse.borrow_mut() = Some(Refusal::new(
        RefusalKind::LowDiskSpace,
        "Only 1 GB is free.",
        "Free some space.",
    ));
    let _started = lanes.start(cx).await;
    bench.runner.end(0, succeeded(""));
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(3600));
    cx.run_until_parked();

    // The refused job's timer and after-job hook never ran; the lane's next try (if any) only
    // asks for its before-job hook again.
    let points: Vec<String> = (0..bench.runner.count())
        .map(|index| bench.runner.launch(index).point)
        .collect();
    assert!(
        points.iter().all(|point| point == "before_job"),
        "{points:?}"
    );
    assert_eq!(lanes.engine.job_tasks(), ["a"], "{points:?}");
}

// A during-job hook slower than its interval never overlaps itself: the tick that finds the last
// run still going is skipped and counted, and the timer stops with the job.
#[gpui::test]
async fn a_slow_during_hook_never_overlaps_and_the_skipped_tick_is_counted(
    cx: &mut TestAppContext,
) {
    let bench = Bench::new(cx);
    let lanes = bench.project(
        "p",
        &table(
            1,
            &["during_job = { run = \"lanes/hooks/tick\", every = \"1m\" }"],
        ),
        &["a"],
    );
    let _started = lanes.start(cx).await;
    let run = lanes.run_of("a");
    assert_eq!(bench.runner.count(), 0);

    cx.executor().advance_clock(Duration::from_secs(60));
    cx.run_until_parked();
    assert_eq!(bench.runner.count(), 1);
    assert_eq!(bench.runner.launch(0).point, "during_job");
    assert_eq!(bench.hooks.skipped_ticks(&run), 0);

    // The next tick finds the first run going.
    cx.executor().advance_clock(Duration::from_secs(60));
    cx.run_until_parked();
    assert_eq!(bench.runner.count(), 1);
    assert_eq!(bench.hooks.skipped_ticks(&run), 1);

    // It ends (a failure is only logged); the tick after it starts a new one.
    bench.runner.end(0, failed(2, "slow and wrong"));
    cx.run_until_parked();
    assert_eq!(lanes.lane(1).state, LaneState::Running);
    cx.executor().advance_clock(Duration::from_secs(60));
    cx.run_until_parked();
    assert_eq!(bench.runner.count(), 2);
    assert_eq!(bench.hooks.skipped_ticks(&run), 1);

    // The job ends: its running hook is stopped and the timer is gone.
    lanes.finish("a", cx);
    assert!(bench.runner.stopped(1));
    cx.executor().advance_clock(Duration::from_secs(600));
    cx.run_until_parked();
    assert_eq!(bench.runner.count(), 2);
    assert!(bench.hooks.hooked_jobs().is_empty());
}

// A job that ends before the first tick runs no during-job hook.
#[gpui::test]
async fn a_job_that_ends_before_the_first_tick_runs_no_during_hook(cx: &mut TestAppContext) {
    let bench = Bench::new(cx);
    let lanes = bench.project(
        "p",
        &table(
            1,
            &["during_job = { run = \"lanes/hooks/tick\", every = \"1m\" }"],
        ),
        &["a"],
    );
    let _started = lanes.start(cx).await;
    lanes.finish("a", cx);
    cx.executor().advance_clock(Duration::from_secs(3600));
    cx.run_until_parked();
    assert_eq!(bench.runner.count(), 0);
    assert!(bench.hooks.hooked_jobs().is_empty());
}

// A tree-created hook naming a mutex holds it for its run and releases it once at its end.
#[gpui::test]
async fn a_tree_created_hook_holds_its_pool_for_its_run(cx: &mut TestAppContext) {
    let world = World::new();
    let bench = Bench::new(cx);
    let _lanes = bench.project(
        "p",
        &table(
            1,
            &["tree_created = { run = \"lanes/hooks/pre\", needs = [\"lock\"] }"],
        ),
        &["a"],
    );
    let project = bench.pools(&world, cx, "p");
    let tree = bench.host.root.join("tree");
    std::fs::create_dir_all(&tree).unwrap();

    // Through the job hook the lanes call.
    let hook = cx.update(|cx| JobHooks::hooks(cx))[0].clone();
    let done = cx.update(|cx| hook.after_tree_created("p", &build_1(), "app", &tree, cx));
    cx.run_until_parked();

    assert_eq!(bench.runner.count(), 1);
    let launch = bench.runner.launch(0);
    assert_eq!(launch.cwd, tree);
    assert_eq!(launch.owner, "tree/build-1");
    assert_eq!(
        lock_holders(&project),
        [(
            "tree/build-1".to_string(),
            Level::Hook {
                point: "tree_created".to_string()
            }
        )]
    );
    // A second asker waits for it.
    let other = watch(cx, project.broker.acquire(ask("other", &[need("lock")])));
    cx.run_until_parked();
    assert!(other.borrow().is_none());

    bench.runner.end(0, succeeded(""));
    cx.run_until_parked();
    assert_eq!(done.await, Ok(()));
    assert_eq!(released_count(&project, "lock"), 1);
    // The waiting asker is granted the pool the hook left.
    let _lease = lease(&other);
    assert_eq!(lock_holders(&project)[0].0, "other");
}

// A tree-created hook that fails leaves the lane waiting with its message.
#[gpui::test]
async fn a_failing_tree_created_hook_is_an_error_with_its_message(cx: &mut TestAppContext) {
    let bench = Bench::new(cx);
    let _lanes = bench.project(
        "p",
        &table(1, &["tree_created = { run = \"lanes/hooks/pre\" }"]),
        &["a"],
    );
    let tree = bench.host.root.join("tree");
    std::fs::create_dir_all(&tree).unwrap();
    let hook = cx.update(|cx| JobHooks::hooks(cx))[0].clone();
    let done = cx.update(|cx| hook.after_tree_created("p", &build_1(), "app", &tree, cx));
    cx.run_until_parked();
    bench.runner.end(0, failed(7, "npm install failed"));
    cx.run_until_parked();
    assert_eq!(
        done.await,
        Err("exit code 7\nnpm install failed".to_string())
    );
}

// A hook waiting on its pool is not charged against its timeout: the cap counts from the process
// start, so an hour in the line does not time a 30 s hook out.
#[gpui::test]
async fn waiting_for_a_pool_is_not_charged_against_the_timeout(cx: &mut TestAppContext) {
    let world = World::new();
    let bench = Bench::new(cx);
    let lanes = bench.project(
        "p",
        &table(1, &[&before(", needs = [\"lock\"], timeout = \"30s\"")]),
        &["a"],
    );
    let project = bench.pools(&world, cx, "p");
    let other = watch(cx, project.broker.acquire(ask("other", &[need("lock")])));
    cx.run_until_parked();
    let held = lease(&other);

    let _started = lanes.start(cx).await;
    let run = job_run(&lanes);
    assert_eq!(lock_waiters(&project), 1);
    assert_eq!(bench.runner.count(), 0);
    cx.executor().advance_clock(Duration::from_secs(3600));
    cx.run_until_parked();
    assert_eq!(bench.runner.count(), 0);
    assert!(matches!(
        lanes.lane(1).reason,
        Some(WaitReason::Pool { .. })
    ));

    drop(held);
    cx.run_until_parked();
    assert_eq!(bench.runner.count(), 1);
    assert_eq!(
        lock_holders(&project),
        [(
            run,
            Level::Hook {
                point: "before_job".to_string()
            }
        )]
    );
    // Just under the cap: still running; the job starts when it succeeds.
    cx.executor().advance_clock(Duration::from_secs(29));
    cx.run_until_parked();
    assert!(!bench.runner.stopped(0));
    bench.runner.end(0, succeeded(""));
    cx.run_until_parked();
    assert_eq!(lanes.engine.job_tasks(), ["a"]);
    assert_eq!(released_count(&project, "lock"), 2);
    assert!(lock_holders(&project).is_empty());
}

// The cap counted from the process start stops a hook that runs too long: its process is
// stopped, the lane waits with the time, and the record says it timed out.
#[gpui::test]
async fn a_hook_past_its_timeout_is_stopped_and_fails(cx: &mut TestAppContext) {
    let world = World::new();
    let bench = Bench::new(cx);
    let lanes = bench.project(
        "p",
        &table(1, &[&before(", needs = [\"lock\"], timeout = \"30s\"")]),
        &["a"],
    );
    let project = bench.pools(&world, cx, "p");

    let _started = lanes.start(cx).await;
    assert_eq!(bench.runner.count(), 1);
    assert_eq!(lock_holders(&project).len(), 1);
    bench.runner.write_partial(0, "partial line\n");
    cx.executor().advance_clock(Duration::from_secs(31));
    cx.run_until_parked();

    assert!(bench.runner.stopped(0));
    assert!(lanes.engine.job_tasks().is_empty());
    assert_eq!(
        lanes.lane(1).reason,
        Some(WaitReason::Hook {
            point: "before_job".to_string(),
            message: "timed out after 30 s\npartial line".to_string(),
        })
    );
    let record = &records(&lanes)["build-1/before_job"];
    assert!(record.timed_out);
    assert_eq!(record.exit, None);
    assert_eq!(record.output_tail, "partial line\n");
    // Its pool went once, at the stop.
    assert!(lock_holders(&project).is_empty());
    assert_eq!(released_count(&project, "lock"), 1);
}

#[test]
fn a_timeout_shows_whole_seconds_or_milliseconds() {
    assert_eq!(format_timeout(Duration::from_secs(30)), "30 s");
    assert_eq!(format_timeout(Duration::from_millis(250)), "250 ms");
    assert_eq!(format_timeout(Duration::from_millis(1500)), "1500 ms");
}

// A profile script given as a relative path fails the hook; nothing is started.
#[gpui::test]
async fn a_relative_profile_script_fails_the_before_hook(cx: &mut TestAppContext) {
    let bench = Bench::new(cx);
    let lanes = bench.project("p", &table(1, &[&before("")]), &["a"]);
    bench.hooks.set_profile(Rc::new(Profile {
        script: PathBuf::from("hooks/mine"),
        asked: RefCell::default(),
    }));

    let _started = lanes.start(cx).await;

    assert_eq!(bench.runner.count(), 0);
    assert_eq!(
        lanes.lane(1).reason,
        Some(WaitReason::Hook {
            point: "before_job".to_string(),
            message: "hook script hooks/mine is not absolute".to_string(),
        })
    );
}

// A declared `run` that is absolute or climbs out of the definitions folder fails the hook.
#[gpui::test]
async fn a_declared_run_that_escapes_the_definitions_fails_the_before_hook(
    cx: &mut TestAppContext,
) {
    for run in ["/etc/hostname", "../outside", "lanes/../../outside"] {
        let bench = Bench::new(cx);
        let hook = format!("before_job = {{ run = \"{run}\" }}");
        let lanes = bench.project("p", &table(1, &[&hook]), &["a"]);

        let _started = lanes.start(cx).await;

        assert_eq!(bench.runner.count(), 0, "{run}");
        assert_eq!(
            lanes.lane(1).reason,
            Some(WaitReason::Hook {
                point: "before_job".to_string(),
                message: format!("hook run {run} must be a relative path without `..`"),
            }),
            "{run}"
        );
    }
}

// A refused pool request fails the hook like a failed run; nothing is left held.
#[gpui::test]
async fn a_hook_whose_pool_is_refused_fails_without_a_process(cx: &mut TestAppContext) {
    let world = World::new();
    let bench = Bench::new(cx);
    let lanes = bench.project(
        "p",
        &table(1, &[&before(", needs = [\"undeclared\"]")]),
        &["a"],
    );
    let project = bench.pools(&world, cx, "p");
    let _started = lanes.start(cx).await;
    assert_eq!(bench.runner.count(), 0);
    let reason = lanes.lane(1).reason.unwrap();
    assert!(
        matches!(&reason, WaitReason::Hook { point, message } if point == "before_job" && message.starts_with("pool request refused")),
        "{reason:?}"
    );
    assert!(lock_holders(&project).is_empty());
    assert_eq!(lock_waiters(&project), 0);
}

// A lane stopped while its hook waits for its pool: the request leaves the line and nothing is
// held or released twice.
#[gpui::test]
async fn a_stop_while_the_hook_waits_for_its_pool_leaves_nothing(cx: &mut TestAppContext) {
    let world = World::new();
    let bench = Bench::new(cx);
    let lanes = bench.project("p", &table(1, &[&before(", needs = [\"lock\"]")]), &["a"]);
    let project = bench.pools(&world, cx, "p");
    let other = watch(cx, project.broker.acquire(ask("other", &[need("lock")])));
    cx.run_until_parked();
    let held = lease(&other);

    let _started = lanes.start(cx).await;
    assert_eq!(lock_waiters(&project), 1);

    cx.update(|cx| {
        lanes
            .lanes
            .stop(LaneTarget::All, Author::Person("kim".to_string()), cx)
            .unwrap()
    });
    cx.run_until_parked();

    assert_eq!(lanes.lane(1).state, LaneState::Stopped);
    assert_eq!(lock_waiters(&project), 0);
    assert_eq!(bench.runner.count(), 0);
    assert_eq!(released_count(&project, "lock"), 0);
    assert!(bench.hooks.hooked_jobs().is_empty());
    drop(held);
    cx.run_until_parked();
    assert!(lock_holders(&project).is_empty());
    assert_eq!(released_count(&project, "lock"), 1);
}

// A lane stopped while its hook runs: the process is stopped and its pool released once.
#[gpui::test]
async fn a_stop_while_the_hook_runs_stops_it_and_releases_its_pool_once(cx: &mut TestAppContext) {
    let world = World::new();
    let bench = Bench::new(cx);
    let lanes = bench.project("p", &table(1, &[&before(", needs = [\"lock\"]")]), &["a"]);
    let project = bench.pools(&world, cx, "p");
    let _started = lanes.start(cx).await;
    assert_eq!(bench.runner.count(), 1);
    assert_eq!(lock_holders(&project).len(), 1);

    cx.update(|cx| {
        lanes
            .lanes
            .stop(LaneTarget::All, Author::Person("kim".to_string()), cx)
            .unwrap()
    });
    cx.run_until_parked();

    assert!(bench.runner.stopped(0));
    assert!(lock_holders(&project).is_empty());
    assert_eq!(released_count(&project, "lock"), 1);
    assert_eq!(bench.hooks.running("p", &build_1()), 0);
}

// The record holds the times, the exit and the tail of the output (at most the configured
// size); the full output is in the log file of the project's folder, overwritten per run.
#[gpui::test]
async fn a_run_leaves_a_record_with_the_output_tail_and_a_log_file(cx: &mut TestAppContext) {
    let bench = Bench::new(cx);
    bench.host.tail.set(5);
    let lanes = bench.project(
        HEX_PROJECT,
        &table(
            1,
            &[&before(""), "after_job = { run = \"lanes/hooks/post\" }"],
        ),
        &["a"],
    );
    let _started = lanes.start(cx).await;
    bench.runner.end(0, succeeded("hello\nworld\n"));
    cx.run_until_parked();
    assert_eq!(lanes.engine.job_tasks(), ["a"]);

    let record = records(&lanes)["build-1/before_job"].clone();
    assert_eq!(
        record,
        HookRecord {
            started: "t1".to_string(),
            ended: "t2".to_string(),
            exit: Some(0),
            timed_out: false,
            output_tail: "orld\n".to_string(),
        }
    );
    let log = bench
        .host
        .logs()
        .join("hooks")
        .join(HEX_DIR)
        .join("build-1-before_job.log");
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "hello\nworld\n");

    // The after-job hook writes its own record and log.
    lanes.finish("a", cx);
    bench.runner.end(1, succeeded("bye\n"));
    cx.run_until_parked();
    let after = bench
        .host
        .logs()
        .join("hooks")
        .join(HEX_DIR)
        .join("build-1-after_job.log");
    assert_eq!(std::fs::read_to_string(&after).unwrap(), "bye\n");
    assert_eq!(records(&lanes).len(), 2);
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "hello\nworld\n");
}

// Two projects in one process: records, logs and work directories are each their own's.
#[gpui::test]
async fn each_projects_hooks_have_their_own_records_and_logs(cx: &mut TestAppContext) {
    let bench = Bench::new(cx);
    let first = bench.project(HEX_PROJECT, &table(1, &[&before("")]), &["a"]);
    let second = bench.project("fedcba987654fedc", &table(1, &[&before("")]), &["b"]);
    let _a = first.start(cx).await;
    let _b = second.start(cx).await;
    assert_eq!(bench.runner.count(), 2);
    let mut projects: Vec<String> = (0..2)
        .map(|index| bench.runner.launch(index).project)
        .collect();
    projects.sort();
    assert_eq!(projects, [HEX_PROJECT, "fedcba987654fedc"]);
    let by_project = |project: &str| {
        (0..2)
            .find(|index| bench.runner.launch(*index).project == project)
            .unwrap()
    };
    bench.runner.end(by_project(HEX_PROJECT), succeeded("one"));
    bench
        .runner
        .end(by_project("fedcba987654fedc"), succeeded("two"));
    cx.run_until_parked();

    assert_eq!(records(&first)["build-1/before_job"].output_tail, "one");
    assert_eq!(records(&second)["build-1/before_job"].output_tail, "two");
    let logs = bench.host.logs().join("hooks");
    assert_eq!(
        std::fs::read_to_string(logs.join(HEX_DIR).join("build-1-before_job.log")).unwrap(),
        "one"
    );
    assert_eq!(
        std::fs::read_to_string(logs.join("fedcba987654").join("build-1-before_job.log")).unwrap(),
        "two"
    );
    assert_eq!(first.engine.job_tasks(), ["a"]);
    assert_eq!(second.engine.job_tasks(), ["b"]);
}

// The working directory is the lane's tree, else its first named directory, else a work
// directory of the hook's own under the project's files folder (mode 0700), writable beside the
// lane's directories and never inside `runs/`.
#[gpui::test]
async fn the_working_directory_is_the_tree_a_lane_directory_or_the_hooks_own(
    cx: &mut TestAppContext,
) {
    let bench = Bench::new(cx);
    let lanes = bench.project("p", &table(1, &[&before("")]), &["a"]);
    let tree = bench.host.root.join("tree");
    let cache = bench.host.root.join("cache");
    let target = bench.host.root.join("target");
    *bench.host.surroundings.borrow_mut() = Surroundings {
        tree: Some(tree.clone()),
        other_trees: vec![bench.host.root.join("second")],
        dirs: BTreeMap::from([
            ("cache".to_string(), cache.clone()),
            ("target".to_string(), target.clone()),
        ]),
        env: vec![EnvEdit::Set {
            name: "JOBS".to_string(),
            value: "4".to_string(),
        }],
    };
    let _started = lanes.start(cx).await;
    let launch = bench.runner.launch(0);
    assert_eq!(launch.cwd, tree);
    assert_eq!(
        launch.writable,
        [
            bench.host.root.join("second"),
            cache.clone(),
            target.clone()
        ]
    );
    let env: BTreeMap<String, String> = launch
        .env
        .iter()
        .filter_map(|edit| match edit {
            EnvEdit::Set { name, value } => Some((name.clone(), value.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(env["JOBS"], "4");
    assert_eq!(env["BONGOS_LANE"], "build-1");
    assert_eq!(env["BONGOS_LANE_KIND"], "build");
    assert_eq!(env["BONGOS_LANE_DIR_CACHE"], cache.to_string_lossy());
    assert_eq!(env["BONGOS_HOOK"], "before_job");
    assert_eq!(env["BONGOS_JOB_RUN"], job_run(&lanes));
    assert_eq!(env["BONGOS_TASK"], "a");
    bench.runner.end(0, succeeded(""));
    cx.run_until_parked();

    // No tree: the first named directory.
    bench.host.surroundings.borrow_mut().tree = None;
    let again = bench.project("q", &table(1, &[&before("")]), &["b"]);
    let _again = again.start(cx).await;
    assert_eq!(bench.runner.launch(1).cwd, cache);
    bench.runner.end(1, succeeded(""));
    cx.run_until_parked();

    // Nothing at all: the hook's own work directory.
    *bench.host.surroundings.borrow_mut() = Surroundings::default();
    let alone = bench.project("r", &table(1, &[&before("")]), &["c"]);
    let _alone = alone.start(cx).await;
    let own = bench
        .host
        .files("r")
        .join("work")
        .join("hooks-build-1")
        .join("before_job");
    assert_eq!(bench.runner.launch(2).cwd, own);
    assert!(own.is_dir());
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&own).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    assert!(!own.starts_with(bench.host.files("r").join("runs")));
    let env = bench.runner.launch(2).env;
    assert!(
        !env.iter()
            .any(|edit| matches!(edit, EnvEdit::Set { name, .. } if name == "JOBS"))
    );
}

// The work directories of lanes that no longer exist are swept; a lane with a hook running keeps
// its own, and nothing else in the work folder is touched.
#[gpui::test]
async fn the_sweep_removes_the_work_directories_of_lanes_that_are_gone(cx: &mut TestAppContext) {
    let bench = Bench::new(cx);
    let text = table(2, &["cleanup = { run = \"lanes/hooks/post\" }"]);
    let _lanes = bench.project("p", &text, &[]);
    cx.update(|cx| HookPoints::register("cleanup", cx));
    let work = bench.host.files("p").join("work");
    for name in [
        "hooks-build-1",
        "hooks-build-2",
        "hooks-build-3",
        "hooks-gone-1",
        "run-1",
    ] {
        std::fs::create_dir_all(work.join(name).join("point")).unwrap();
    }

    // A hook of lane build-3, which the table does not have, runs while the sweep goes.
    let running = cx.update(|cx| {
        bench
            .hooks
            .run("p", &LaneId::new("build", 3), "cleanup", cx)
    });
    cx.run_until_parked();
    assert_eq!(bench.runner.count(), 1);
    assert_eq!(bench.hooks.running("p", &LaneId::new("build", 3)), 1);
    let sweep = cx.update(|cx| bench.hooks.sweep("p", Some(&text), cx));
    sweep.await;
    let left = |work: &Path| -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(work)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    assert_eq!(
        left(&work),
        ["hooks-build-1", "hooks-build-2", "hooks-build-3", "run-1"]
    );

    // It ends; the next sweep takes the directory.
    bench.runner.end(0, succeeded(""));
    cx.run_until_parked();
    assert_eq!(running.await, HookOutcome::Done);
    assert_eq!(bench.hooks.running("p", &LaneId::new("build", 3)), 0);
    let sweep = cx.update(|cx| bench.hooks.sweep("p", Some(&text), cx));
    sweep.await;
    assert_eq!(left(&work), ["hooks-build-1", "hooks-build-2", "run-1"]);

    // A table that does not parse removes nothing.
    let sweep = cx.update(|cx| bench.hooks.sweep("p", Some("not a table ["), cx));
    sweep.await;
    assert_eq!(left(&work), ["hooks-build-1", "hooks-build-2", "run-1"]);
}

#[test]
fn hook_declarations_are_read_with_their_needs_times_and_permissions() {
    let text = "schema = 1\n[[kind]]\nname = \"build\"\n[kind.binding]\n[kind.binding.hooks]\nbefore_job = { run = \"lanes/hooks/pre\", needs = [\"disk-io\", { pool = \"gpu\", count = 2 }], timeout = \"10m\", permissions = { commands = [\"git\"] } }\nduring_job = { run = \"lanes/hooks/tick\", every = \"15m\", needs = \"disk-io\" }\n\n[[kind]]\nname = \"docs\"\n";
    let decls = hook_decls(text, "build").unwrap();
    assert_eq!(
        decls.keys().collect::<Vec<_>>(),
        ["before_job", "during_job"]
    );
    let before: &HookDecl = &decls["before_job"];
    assert_eq!(before.run, "lanes/hooks/pre");
    assert_eq!(before.needs.len(), 2);
    assert_eq!(before.needs[1].count, Some(2));
    assert_eq!(before.timeout, Some(Duration::from_secs(600)));
    assert_eq!(before.permissions.commands, ["git"]);
    assert_eq!(decls["during_job"].every, Some(Duration::from_secs(900)));
    assert_eq!(decls["during_job"].needs.len(), 1);
    assert!(hook_decls(text, "docs").unwrap().is_empty());
    assert!(hook_decls(text, "other").unwrap().is_empty());

    let no_run = "schema = 1\n[[kind]]\nname = \"build\"\n[kind.binding]\n[kind.binding.hooks]\nbefore_job = { timeout = \"1m\" }\n";
    let error = hook_decls(no_run, "build").unwrap_err();
    assert!(error.starts_with("lanes/lanes.toml line 6: "), "{error}");
    let bad_time = "schema = 1\n[[kind]]\nname = \"build\"\n[kind.binding]\n[kind.binding.hooks]\nbefore_job = { run = \"x\", timeout = \"soon\" }\n";
    assert!(hook_decls(bad_time, "build").unwrap_err().contains("soon"));
}

#[test]
fn a_during_job_every_below_a_minute_is_refused_but_a_timeout_may_be_seconds() {
    let hook = |fields: &str| {
        format!(
            "schema = 1\n[[kind]]\nname = \"build\"\n[kind.binding]\n[kind.binding.hooks]\nduring_job = {{ run = \"x\", {fields} }}\n"
        )
    };
    let error = hook_decls(&hook("every = \"30s\""), "build").unwrap_err();
    assert!(error.contains("below one minute"), "{error}");
    let decls = hook_decls(&hook("timeout = \"30s\""), "build").unwrap();
    assert_eq!(decls["during_job"].timeout, Some(Duration::from_secs(30)));
}

#[test]
fn the_hook_environment_puts_the_binding_first_and_the_hooks_own_last() {
    let surroundings = Surroundings {
        tree: None,
        other_trees: Vec::new(),
        dirs: BTreeMap::from([("build-cache".to_string(), PathBuf::from("/c"))]),
        env: vec![EnvEdit::Set {
            name: "BONGOS_HOOK".to_string(),
            value: "spoofed".to_string(),
        }],
    };
    let env = hook_env(&build_1(), "during_job", Some("run-7"), None, &surroundings);
    let last = |name: &str| {
        env.iter().rev().find_map(|edit| match edit {
            EnvEdit::Set { name: set, value } if set == name => Some(value.clone()),
            _ => None,
        })
    };
    assert_eq!(last("BONGOS_HOOK").as_deref(), Some("during_job"));
    assert_eq!(last("BONGOS_JOB_RUN").as_deref(), Some("run-7"));
    assert_eq!(last("BONGOS_TASK"), None);
    assert_eq!(last("BONGOS_LANE_DIR_BUILD_CACHE").as_deref(), Some("/c"));
    assert_eq!(record_key(&build_1(), "before_job"), "build-1/before_job");
}

// A runner that cannot start the process fails the hook with its reason.
#[gpui::test]
async fn a_process_that_cannot_start_fails_the_hook(cx: &mut TestAppContext) {
    let bench = Bench::new(cx);
    let lanes = bench.project("p", &table(1, &[&before("")]), &["a"]);
    *bench.runner.refuse.borrow_mut() = Some("install Python 3.8+".to_string());
    let _started = lanes.start(cx).await;
    assert_eq!(
        lanes.lane(1).reason,
        Some(WaitReason::Hook {
            point: "before_job".to_string(),
            message: "install Python 3.8+".to_string(),
        })
    );
    assert!(lanes.engine.job_tasks().is_empty());
}

// The definitions are read at the job's definition commit.
#[gpui::test]
async fn the_hooks_are_read_at_the_jobs_definition_commit(cx: &mut TestAppContext) {
    let bench = Bench::new(cx);
    let lanes = bench.project("p", &table(1, &[&before("")]), &["a"]);
    let _started = lanes.start(cx).await;
    let job = lanes.lane(1).job.expect("the lane holds the job");
    assert!(job.definition_commit.is_some());
    assert!(bench.host.asked.borrow().contains(&job.definition_commit));
}

// A start after a handover that finished (the broker was drained and never undrained) drops that
// broker; a start with a broker that was never drained keeps it and starts it.
#[gpui::test]
async fn a_writer_start_after_a_handover_drops_the_drained_broker(cx: &mut TestAppContext) {
    let world = World::new();
    let checks = PoolsForChecks::new();
    let participant = PoolsParticipant::new(checks.clone());
    let handed_over = world.project(
        cx,
        "p",
        host(1),
        vec![pool("jobs", PoolKind::Rw, 1)],
        vec![],
    );
    let kept = world.project(
        cx,
        "q",
        host(1),
        vec![pool("jobs", PoolKind::Rw, 1)],
        vec![],
    );
    checks.insert(handed_over.broker.clone());
    checks.insert(kept.broker.clone());
    let drained = handed_over.broker.drain();
    cx.run_until_parked();
    cx.foreground_executor().block_on(drained);

    cx.update(|cx| participant.started("p", cx));
    cx.update(|cx| participant.started("q", cx));
    cx.run_until_parked();

    // No repository is open in the test, so no fresh broker replaces the dropped one.
    assert!(checks.broker("p").is_none());
    assert!(Rc::ptr_eq(&checks.broker("q").unwrap(), &kept.broker));
}

/// Counts the starts it is told of.
struct StartCounter(Rc<Cell<u32>>);

impl bongos_engine_host::WriterParticipant for StartCounter {
    fn started(&self, _project: &str, _cx: &mut App) {
        self.0.set(self.0.get() + 1);
    }

    fn drain(&self, _project: &str, _cx: &mut App) -> Task<()> {
        Task::ready(())
    }

    fn undrain(&self, _project: &str, _cx: &mut App) -> anyhow::Result<()> {
        Ok(())
    }
}

// A window announces itself as the writer before it lists the repository as open, in the same
// update: a start that finds no repository is repeated once, after the update, and not again.
#[gpui::test]
async fn a_start_before_the_repository_is_listed_is_repeated_once(cx: &mut TestAppContext) {
    let starts = Rc::new(Cell::new(0));
    cx.update(|cx| {
        bongos_engine_host::WriterParticipants::register(Rc::new(StartCounter(starts.clone())), cx);
        bongos_engine_host::WriterParticipants::register(
            Rc::new(PoolsParticipant::new(PoolsForChecks::new())),
            cx,
        );
        bongos_engine_host::WriterParticipants::started("p", cx);
    });
    assert_eq!(
        starts.get(),
        2,
        "the start is repeated once, after the update"
    );
    cx.run_until_parked();
    assert_eq!(starts.get(), 2, "and not again");
}

fn settings() -> PoolsSettings {
    PoolsSettings {
        enabled: true,
        machine_store_dir: None,
        poll_interval: Duration::from_millis(250),
        lock_timeout: Duration::from_secs(5),
        mixed_head: Duration::from_secs(5),
        guard_interval: Duration::from_secs(5),
        guard_settle: Duration::from_secs(5),
        guard_script_timeout: Duration::from_secs(30),
        max_hold: None,
    }
}

// The event loop that declares the pools of each new verified commit: it answers a commit with
// the pools its file gives, runs guard scripts from its copy, passes the texts on, skips other
// events and a commit it cannot read, and goes on; events sent before it started are not lost.
#[gpui::test]
async fn each_new_verified_commit_declares_its_pools(cx: &mut TestAppContext) {
    let world = World::new();
    let project = world.project(
        cx,
        "p",
        host(1),
        vec![pool("jobs", PoolKind::Rw, 1)],
        vec![],
    );
    let (sender, receiver) = mpsc::unbounded();
    // An event queued before the loop started.
    sender
        .unbounded_send(RepoEvent::VerifiedCommitChanged {
            commit: "early".to_string(),
        })
        .unwrap();
    let seen: Rc<RefCell<Vec<CommitTexts>>> = Rc::default();
    let read: ReadCommit = Rc::new(|commit| {
        async move {
            if commit == "broken" {
                return Err("no such commit".to_string());
            }
            Ok(CommitTexts {
                pools: format!("schema = 1\n[[pool]]\nname = \"{commit}\"\nkind = \"mutex\"\n"),
                lanes: Some(format!("lanes of {commit}")),
                queues: String::new(),
                triggers: String::new(),
                hosted: None,
                definitions: Some(CommitPin {
                    path: std::path::PathBuf::from(format!("/pins/{commit}/definitions")),
                    keep: std::sync::Arc::new(()),
                }),
            })
        }
        .boxed_local()
    });
    let sink = seen.clone();
    let changed: OnCommit = Rc::new(move |texts| sink.borrow_mut().push(texts.clone()));
    redeclare_on_new_commits(&project.broker, receiver, settings(), None, read, changed);

    sender
        .unbounded_send(RepoEvent::MasterSplit {
            change_id: "c".to_string(),
            main: "m".to_string(),
            verified: "v".to_string(),
        })
        .unwrap();
    sender
        .unbounded_send(RepoEvent::VerifiedCommitChanged {
            commit: "broken".to_string(),
        })
        .unwrap();
    sender
        .unbounded_send(RepoEvent::VerifiedCommitChanged {
            commit: "later".to_string(),
        })
        .unwrap();
    cx.run_until_parked();

    let declared: Vec<String> = project
        .project_store
        .read()
        .unwrap()
        .pools
        .keys()
        .cloned()
        .collect();
    assert!(declared.contains(&"early".to_string()), "{declared:?}");
    assert!(declared.contains(&"later".to_string()), "{declared:?}");
    assert!(!declared.contains(&"broken".to_string()));
    assert_eq!(
        project.broker.definitions(),
        Some(std::path::PathBuf::from("/pins/later/definitions")),
        "guard scripts run from the latest commit's copy"
    );
    let lanes: Vec<Option<String>> = seen
        .borrow()
        .iter()
        .map(|texts| texts.lanes.clone())
        .collect();
    assert_eq!(
        lanes,
        [
            Some("lanes of early".to_string()),
            Some("lanes of later".to_string())
        ]
    );
}
