//! Fixtures of the pool tests, also compiled for the views' tests (feature `test-support`): the
//! broker against real stores in temporary directories, with the liveness of every process, the
//! clock and the guard readings decided by the test. Time moves only when the test advances both
//! the executor's clock and the stores' clock; and a project repository with committed definitions.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::PoolsSettings;
use bongos_pools_model::{
    GuardCheck, Holder, HolderLabel, HolderPath, HostRef, Level, Need, OwnerKey, PoolKind,
};
use bongos_project_repo::{
    Git, Identity, LoadedProject, Location, MAIN_BRANCH, ProjectRepo, StateHandle,
};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_work_engine::project_repos::OpenProjectRepos;
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use gpui::TestAppContext;
use settings::{Settings as _, SettingsStore};

use crate::store_test_support::{Liveness, writer};
use crate::{
    BrokerParts, BrokerTiming, DeclareOutcome, GuardReaders, Lease, LockWait, MachineStore,
    MachineStores, PoolBroker, PoolConfig, PoolsEvent, ProjectRef, ProjectStore, Refused, Request,
    ScriptOutput, ScriptRun, StoreContext, Waiting,
};

pub const START: u64 = 1_700_000_000_000;
pub const POLL: Duration = Duration::from_millis(1000);
pub const GIB: u64 = 1024 * 1024 * 1024;
pub const MIXED_HEAD: Duration = Duration::from_secs(60);

/// The stores' clock, moved by the test.
#[derive(Clone)]
pub struct Clock(Arc<AtomicU64>);

impl Clock {
    pub fn new() -> Clock {
        Clock(Arc::new(AtomicU64::new(START)))
    }

    fn advance(&self, by: Duration) {
        self.0
            .fetch_add(u64::try_from(by.as_millis()).unwrap(), Ordering::SeqCst);
    }
}

/// Guard readings the test sets, and how often each was read.
#[derive(Default)]
pub struct FakeReaders {
    pub memory: Mutex<Option<u64>>,
    pub script: Mutex<Option<Result<ScriptOutput, String>>>,
    /// Free bytes of every disk path; `None` reads nothing.
    pub disk: Mutex<Option<u64>>,
    /// Every path a disk reading was asked for.
    pub disk_paths: Mutex<Vec<PathBuf>>,
    /// When set, the next script run waits for it (its sender sent or dropped) before answering.
    pub script_gate: Mutex<Option<oneshot::Receiver<()>>>,
    pub script_runs: AtomicU64,
    /// The folder each script run was asked to run in, in order.
    pub script_dirs: Mutex<Vec<Option<PathBuf>>>,
    pub memory_reads: AtomicU64,
}

impl GuardReaders for FakeReaders {
    fn free_memory_bytes(&self) -> Option<u64> {
        self.memory_reads.fetch_add(1, Ordering::SeqCst);
        *self.memory.lock().unwrap()
    }

    fn free_disk_bytes(&self, path: &Path) -> Option<u64> {
        self.disk_paths.lock().unwrap().push(path.to_path_buf());
        *self.disk.lock().unwrap()
    }

    fn run_script(
        &self,
        run: ScriptRun,
        _executor: gpui::BackgroundExecutor,
    ) -> BoxFuture<'static, Result<ScriptOutput, String>> {
        self.script_runs.fetch_add(1, Ordering::SeqCst);
        self.script_dirs.lock().unwrap().push(run.dir);
        let answer = self
            .script
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| Err("no script answer set".to_string()));
        let gate = self.script_gate.lock().unwrap().take();
        async move {
            if let Some(gate) = gate {
                let _ = gate.await;
            }
            answer
        }
        .boxed()
    }
}

/// One project's broker and what the test needs to drive it.
pub struct Project {
    pub broker: Rc<PoolBroker>,
    pub project_store: Arc<ProjectStore>,
    pub machine: Arc<MachineStore>,
    pub readers: Arc<FakeReaders>,
    pub events: Rc<RefCell<Vec<PoolsEvent>>>,
    pub root: tempfile::TempDir,
}

/// Every broker of a test shares one machine directory, one liveness and one clock.
pub struct World {
    pub machine_dir: tempfile::TempDir,
    pub live: Arc<Liveness>,
    pub clock: Clock,
}

impl World {
    pub fn new() -> World {
        World {
            machine_dir: tempfile::tempdir().unwrap(),
            live: Liveness::new(),
            clock: Clock::new(),
        }
    }

    pub fn context(&self, host: HostRef) -> StoreContext {
        let live = self.live.clone();
        let clock = self.clock.clone();
        StoreContext::new(
            host,
            move |pid, start| start == 1_000 + u64::from(pid) && !live.is_dead(pid),
            move || bongos_pools_model::Timestamp(clock.0.load(Ordering::SeqCst)),
        )
    }

    /// A broker of project `id` for `host`, with `project` and `machine` pools declared and none
    /// refused.
    pub fn project(
        &self,
        cx: &mut TestAppContext,
        id: &str,
        host: HostRef,
        project: Vec<PoolConfig>,
        machine: Vec<PoolConfig>,
    ) -> Project {
        let (project, outcome) = self.project_declared(cx, id, host, project, machine);
        assert!(outcome.refused.is_empty(), "{outcome:?}");
        project
    }

    /// A broker of project `id` for `host` and what declaring its pools gave.
    pub fn project_declared(
        &self,
        cx: &mut TestAppContext,
        id: &str,
        host: HostRef,
        project: Vec<PoolConfig>,
        machine: Vec<PoolConfig>,
    ) -> (Project, DeclareOutcome) {
        let root = tempfile::tempdir().unwrap();
        let location = location(root.path(), id);
        let context = self.context(host);
        let (project_store, _) = ProjectStore::open(writer(&location), context.clone()).unwrap();
        let project_store = Arc::new(project_store);
        let stores = MachineStores::open(
            self.machine_dir.path().to_path_buf(),
            context,
            LockWait::once(),
            id,
        )
        .unwrap();
        let machine_store = stores.patient.clone();
        let readers = Arc::new(FakeReaders::default());
        let broker = Rc::new(PoolBroker::new(BrokerParts {
            project: ProjectRef {
                id: id.to_string(),
                name: format!("Project {id}"),
            },
            project_store: project_store.clone(),
            machine: Some(stores),
            readers: readers.clone(),
            definitions: None,
            disk_root: root.path().to_path_buf(),
            timing: timing(),
            foreground: cx.foreground_executor().clone(),
            background: cx.executor(),
            keep: None,
        }));
        let events = Rc::new(RefCell::new(Vec::new()));
        let sink = events.clone();
        broker.subscribe(move |event| sink.borrow_mut().push(event.clone()));
        let declared = broker.declare(project, machine);
        cx.run_until_parked();
        let outcome = cx
            .foreground_executor()
            .block_on(declared)
            .expect("declaring the pools");
        let project = Project {
            broker,
            project_store,
            machine: machine_store,
            readers,
            events,
            root,
        };
        (project, outcome)
    }

    /// Another broker of the same project with nothing declared, to stand in for one dropped.
    pub fn bare_broker(&self, cx: &TestAppContext, project: &Project) -> PoolBroker {
        PoolBroker::new(BrokerParts {
            project: project.broker.project().clone(),
            project_store: project.project_store.clone(),
            machine: None,
            readers: project.readers.clone(),
            definitions: None,
            disk_root: std::env::temp_dir(),
            timing: timing(),
            foreground: cx.foreground_executor().clone(),
            background: cx.executor(),
            keep: None,
        })
    }

    /// Moves both clocks on by `by`, one poll interval at a time, running everything due.
    pub fn advance(&self, cx: &mut TestAppContext, by: Duration) {
        let mut left = by;
        while !left.is_zero() {
            let step = left.min(POLL);
            self.clock.advance(step);
            cx.executor().advance_clock(step);
            cx.run_until_parked();
            left -= step;
        }
    }
}

pub fn timing() -> BrokerTiming {
    BrokerTiming {
        poll_interval: POLL,
        guard_interval: Duration::from_secs(5),
        guard_script_timeout: Duration::from_secs(30),
        max_hold: None,
        mixed_head: MIXED_HEAD,
    }
}

pub fn location(root: &Path, id: &str) -> Location {
    let folder = root.join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    Location {
        id: id.to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    }
}

pub fn pool(name: &str, kind: PoolKind, size: u32) -> PoolConfig {
    PoolConfig {
        name: name.to_string(),
        kind,
        size,
        guard: None,
        settle_seconds: 5,
        hold_while_waiting: false,
        releasable: false,
        max_hold: None,
    }
}

pub fn guarded(name: &str, kind: PoolKind, check: GuardCheck) -> PoolConfig {
    PoolConfig {
        guard: Some(check),
        ..pool(name, kind, 1)
    }
}

pub fn holder(owner: &str, level: Level) -> Holder {
    Holder {
        project: String::new(),
        path: HolderPath {
            owner: OwnerKey(owner.to_string()),
            level,
        },
        label: HolderLabel(format!("holder {owner}")),
        host: HostRef { pid: 0, start: 0 },
        process: None,
    }
}

pub fn need(pool: &str) -> Need {
    Need {
        pool: pool.to_string(),
        mode: None,
        count: None,
    }
}

pub fn ask(owner: &str, needs: &[Need]) -> Request {
    Request {
        needs: needs.to_vec(),
        holder: holder(owner, Level::Job),
    }
}

pub type Outcome = Rc<RefCell<Option<Result<Lease, Refused>>>>;

/// Awaits the wait in a task and keeps what it resolves to.
pub fn watch(cx: &TestAppContext, waiting: Waiting) -> Outcome {
    let outcome: Outcome = Rc::new(RefCell::new(None));
    let sink = outcome.clone();
    cx.foreground_executor()
        .spawn(async move {
            let answer = waiting.ready().await;
            *sink.borrow_mut() = Some(answer);
        })
        .detach();
    outcome
}

pub fn lease(outcome: &Outcome) -> Lease {
    match outcome.borrow_mut().take() {
        Some(Ok(lease)) => lease,
        other => panic!("expected a lease, got {other:?}"),
    }
}

/// The definitions of a project `p` with one task.
pub fn definitions() -> bongos_project_repo_model::DefinitionTree {
    use bongos_project_repo_model::{DefinitionTree, RelPath};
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

/// A project `p` whose one commit, the verified one, has `files` in its definitions.
pub async fn project_with(root: &std::path::Path, files: &[(&str, &str)]) -> ProjectRepo {
    let location = location(root, "p");
    let definitions = location.repository.join(DEFINITIONS_DIR);
    let project = ("project.toml", "schema = 1\nid = \"p\"\ntitle = \"P\"\n");
    for (path, text) in std::iter::once(&project).chain(files) {
        let path = definitions.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    std::fs::create_dir_all(&location.files).unwrap();
    let git = Git::locate().expect("git is installed").isolated();
    git.init_repo(&location.repository, MAIN_BRANCH)
        .await
        .unwrap();
    git.commit_all(&location.repository, "create", &Identity::default())
        .await
        .unwrap();
    let commit = git
        .rev_parse(&location.repository, MAIN_BRANCH)
        .await
        .unwrap();
    let writer = crate::store_test_support::writer(&location);
    writer
        .transact(|tx| tx.set_verified_commit(&commit, Arc::new(self::definitions())))
        .unwrap();
    ProjectRepo::new(location, git).with_state(StateHandle::Writer(writer))
}

/// Pools on, the machine store in `machine`, and `repo` the only open project.
pub fn use_pools_settings(cx: &mut TestAppContext, machine: &std::path::Path, repo: &ProjectRepo) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        PoolsSettings::register(cx);
        PoolsSettings::override_global(
            PoolsSettings {
                enabled: true,
                machine_store_dir: Some(machine.to_path_buf()),
                poll_interval: std::time::Duration::from_millis(250),
                lock_timeout: std::time::Duration::from_secs(5),
                mixed_head: std::time::Duration::from_secs(5),
                guard_interval: std::time::Duration::from_secs(5),
                guard_settle: std::time::Duration::from_secs(5),
                guard_script_timeout: std::time::Duration::from_secs(30),
                max_hold: None,
            },
            cx,
        );
        OpenProjectRepos::list_for_test(LoadedProject::new(repo.clone()), cx);
    });
}
