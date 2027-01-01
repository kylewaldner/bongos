//! The world the lifecycle tests share, for other crates' tests too with the `test-support`
//! feature: a temporary work tree with one leaf, a profile layer of definitions, a lifecycle over
//! the scripted [`FakeRunner`], and an engine over it with task writes in memory.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use bongos_work::WriteError;
use bongos_work::registry_engine::ActiveRun;
use bongos_work_model::commands::{Change, Context, Write};
use bongos_work_model::store::{Project, Task, WorkTree};
use bongos_work_model::{Kind, TaskFile, Todo, TodoState};
use bongos_workflow_model::LayerDirs;
use bongos_workflow_model::NodeKey;
use bongos_workflow_model::definition::AgentKind;
use bongos_workflow_model::layers::DEFINITION_FILE;
use gpui::TestAppContext;
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::WorkflowsSettings;
use crate::builtin_merge::{MergeRefusal, MergeRequest};
use crate::engine::{EngineRunner, WorkflowEngine};
use crate::lifecycle::{
    Lifecycle, RunStatus, RunWorktrees, StartChecks, StartContext, StartRequest,
};
use crate::runtime::Runner;
use crate::runtime::fake::FakeRunner;
use crate::task_link::{TaskWrites, WriteCommand, gate_key};
use crate::worktrees::{RunWorktree, TaskCheckout, WorktreeError};

pub const LEAF: &str = "leaf-id";
pub const GROUP: &str = "group-id";
pub const TASK_BRANCH: &str = "task/login";

pub const SINGLE: &str = r#"
schema = 1
name = "single"
start = "work"

[nodes.work]
kind = "agent"
prompt = "work.md"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

pub const TWO: &str = r#"
schema = 1
name = "two"
start = "plan"

[nodes.plan]
kind = "agent"
prompt = "work.md"
output = { summary = { type = "text" } }
routes = [{ to = "work" }]

[nodes.work]
kind = "agent"
prompt = "work.md"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

pub const FAN: &str = r#"
schema = 1
name = "fan"
start = "split"

[nodes.split]
kind = "agent"
prompt = "work.md"
output = { summary = { type = "text" } }
routes = [{ to = ["a", "b", "c"] }]

[nodes.a]
kind = "agent"
prompt = "work.md"
output = { summary = { type = "text" } }
routes = [{ to = "gather" }]

[nodes.b]
kind = "agent"
prompt = "work.md"
output = { summary = { type = "text" } }
routes = [{ to = "gather" }]

[nodes.c]
kind = "agent"
prompt = "work.md"
output = { summary = { type = "text" } }
routes = [{ to = "gather" }]

[nodes.gather]
kind = "agent"
prompt = "work.md"
join = { wait = "all" }
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

pub const REVIEWED: &str = r#"
schema = 1
name = "reviewed"
start = "work"

[nodes.work]
kind = "agent"
prompt = "work.md"
gate = { when = "after", question = "Good?" }
output = { summary = { type = "text" }, verdict = { type = "choice", values = ["ship", "hold"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// Needs `task.pr`, Claude with the `github` MCP server, and a program interpreter.
pub const FULL: &str = r#"
schema = 1
name = "full"
start = "work"

[inputs]
pr = { type = "text", from = "task.pr", required = true }

[nodes.work]
kind = "agent"
prompt = "work.md"
allowed_tools = ["mcp__github__*"]
output = { summary = { type = "text" } }
routes = [{ to = "check" }]

[nodes.check]
kind = "program"
script = "check.py"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

pub const BROKEN: &str = r#"
schema = 1
name = "broken"
start = "work"

[nodes.work]
kind = "agent"
routes = [{ to = "nowhere" }]
"#;

/// The start checks, scripted.
#[derive(Default)]
pub struct Checks {
    pub agent: Option<String>,
    pub interpreter: Option<String>,
    pub mcp: Option<BTreeSet<String>>,
}

impl StartChecks for Checks {
    fn agent(&self, _kind: AgentKind) -> Result<(), String> {
        self.agent.clone().map_or(Ok(()), Err)
    }

    fn interpreter(&self) -> Result<(), String> {
        self.interpreter.clone().map_or(Ok(()), Err)
    }

    fn mcp_servers(&self, _kind: AgentKind) -> Option<BTreeSet<String>> {
        self.mcp.clone()
    }
}

/// Run worktrees as plain directories, with an error to return instead when set.
pub struct DirWorktrees {
    pub root: PathBuf,
    pub error: Arc<std::sync::Mutex<Option<WorktreeError>>>,
}

impl RunWorktrees for DirWorktrees {
    fn create(
        &mut self,
        task: &TaskCheckout,
        run_id: &str,
        attempt: u32,
        _settings: &WorkflowsSettings,
    ) -> Result<RunWorktree, WorktreeError> {
        if let Some(error) = self.error.lock().unwrap().clone() {
            return Err(error);
        }
        if task.worktree.is_none() {
            return Err(WorktreeError::NotStarted);
        }
        let run_dir = self.root.join(format!("{}-{run_id}-{attempt}", task.slug));
        let path = run_dir.join("run");
        fs::create_dir_all(&path).unwrap();
        Ok(RunWorktree {
            git_dir: run_dir.join("git"),
            run_dir,
            path,
            branch: format!("{TASK_BRANCH}-run-{attempt}"),
        })
    }

    fn group_run(
        &mut self,
        _repo: &Path,
        slug: &str,
        group_branch: &str,
        run_id: &str,
        attempt: u32,
        _settings: &WorkflowsSettings,
    ) -> Result<RunWorktree, WorktreeError> {
        if let Some(error) = self.error.lock().unwrap().clone() {
            return Err(error);
        }
        let run_dir = self.root.join(format!("{slug}-{run_id}-{attempt}"));
        let path = run_dir.join("run");
        fs::create_dir_all(&path).unwrap();
        Ok(RunWorktree {
            git_dir: run_dir.join("git"),
            run_dir,
            path,
            branch: format!("{group_branch}-run-{attempt}"),
        })
    }

    fn lane(
        &mut self,
        task: &TaskCheckout,
        run_id: &str,
        attempt: u32,
        path: &Path,
        _common_dir: Option<&Path>,
        _settings: &WorkflowsSettings,
    ) -> Result<RunWorktree, WorktreeError> {
        if let Some(error) = self.error.lock().unwrap().clone() {
            return Err(error);
        }
        let run_dir = self.root.join(format!("{}-{run_id}-{attempt}", task.slug));
        fs::create_dir_all(&run_dir).unwrap();
        Ok(RunWorktree {
            git_dir: run_dir.join("git"),
            run_dir,
            path: path.to_path_buf(),
            branch: format!("{TASK_BRANCH}-run-{attempt}"),
        })
    }
}

/// A temporary work tree (a project whose top group holds one leaf), a profile layer of
/// definitions, and a lifecycle over a [`FakeRunner`].
pub struct World {
    _temp: TempDir,
    pub root: PathBuf,
    pub dirs: LayerDirs,
    pub tree: WorkTree,
    pub checks: Checks,
    pub worktree_error: Arc<std::sync::Mutex<Option<WorktreeError>>>,
}

pub fn todo(name: &str, workflow: Option<&str>, state: TodoState) -> Todo {
    Todo {
        id: None,
        name: name.to_string(),
        role: None,
        workflow: workflow.map(str::to_string),
        state,
        started: None,
        extra: Default::default(),
    }
}

pub fn task(dir: PathBuf, file: TaskFile, children: Vec<Task>) -> Task {
    Task {
        slug: dir.file_name().unwrap().to_string_lossy().into_owned(),
        dir,
        file: Some(file),
        artifacts: None,
        errors: Vec::new(),
        definition: None,
        pending: None,
        needs_conversion: false,
        done_hold: None,
        broken_edges: Vec::new(),
        files: BTreeMap::<PathBuf, SystemTime>::new(),
        hashes: BTreeMap::new(),
        children,
    }
}

impl World {
    pub fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let profile = root.join("workflows");
        for (name, text) in [
            ("single", SINGLE),
            ("two", TWO),
            ("fan", FAN),
            ("reviewed", REVIEWED),
            ("full", FULL),
            ("broken", BROKEN),
        ] {
            write_definition(&profile, name, text);
        }
        fs::write(profile.join("full").join("check.py"), "print('ok')\n").unwrap();
        let task_worktree = root.join("task-worktree");
        fs::create_dir_all(&task_worktree).unwrap();

        let mut leaf_file = TaskFile::new("Add login", Kind::PrShip);
        leaf_file.id = LEAF.to_string();
        leaf_file.branch = Some(TASK_BRANCH.to_string());
        leaf_file.worktree = Some(task_worktree.to_string_lossy().into_owned());
        leaf_file.todos = vec![
            todo("design", None, TodoState::Done),
            todo("implement", Some("single"), TodoState::Open),
        ];
        let project_dir = root.join("work").join("app");
        let leaf = task(
            project_dir.join("tasks").join("login"),
            leaf_file,
            Vec::new(),
        );
        let mut group_file = TaskFile::new("App", Kind::Other);
        group_file.id = GROUP.to_string();
        let group = task(project_dir, group_file, vec![leaf]);
        let tree = WorkTree {
            root: root.join("work"),
            projects: vec![Project {
                slug: "app".to_string(),
                file: None,
                task: group,
            }],
            ..WorkTree::default()
        };
        Self {
            _temp: temp,
            dirs: LayerDirs {
                profile: Some(profile),
                ..LayerDirs::default()
            },
            root,
            tree,
            checks: Checks::default(),
            worktree_error: Arc::default(),
        }
    }

    pub fn profile(&self) -> &Path {
        self.dirs.profile.as_deref().unwrap()
    }

    pub fn leaf_file(&mut self) -> &mut TaskFile {
        self.tree.projects[0].task.children[0]
            .file
            .as_mut()
            .unwrap()
    }

    pub fn settings(&self) -> WorkflowsSettings {
        let mut settings = WorkflowsSettings {
            enabled: true,
            min_free_disk_mb: 0,
            ..WorkflowsSettings::default()
        };
        settings.limits.retries = 0;
        settings
    }

    /// A lifecycle with plain-directory worktrees.
    pub fn lifecycle(&self) -> Lifecycle<FakeRunner> {
        let worktrees = DirWorktrees {
            root: self.root.join("runs"),
            error: self.worktree_error.clone(),
        };
        Lifecycle::new(FakeRunner::new(), Box::new(worktrees), self.settings())
    }

    pub fn start(
        &self,
        lifecycle: &mut Lifecycle<FakeRunner>,
        request: StartRequest,
    ) -> Result<String, crate::lifecycle::Refusal> {
        self.start_with(lifecycle, request, None)
    }

    pub fn start_with<R: Runner>(
        &self,
        lifecycle: &mut Lifecycle<R>,
        request: StartRequest,
        active_run: Option<ActiveRun>,
    ) -> Result<String, crate::lifecycle::Refusal> {
        let context = StartContext {
            tree: &self.tree,
            active_run,
            checks: &self.checks,
            definition_commit: None,
            definitions: None,
            repos: Vec::new(),
        };
        lifecycle.start(request, &self.dirs, &context)
    }
}

pub fn write_definition(profile: &Path, name: &str, text: &str) {
    let dir = profile.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(DEFINITION_FILE), text).unwrap();
    fs::write(dir.join("work.md"), "Do the work\n").unwrap();
}

pub fn with_workflow(name: &str) -> StartRequest {
    StartRequest {
        workflow: Some(name.to_string()),
        ..StartRequest::new(LEAF)
    }
}

/// Ticks until nothing changes.
pub fn settle<R: Runner>(lifecycle: &mut Lifecycle<R>) {
    for _ in 0..50 {
        if !lifecycle.tick() {
            return;
        }
    }
}

/// Lets every try in flight finish, then settles.
pub fn finish_all(lifecycle: &mut Lifecycle<FakeRunner>) {
    for _ in 0..50 {
        lifecycle.runtime_mut().runner_mut().release_all();
        if !lifecycle.tick() && lifecycle.runtime().runner().in_flight().is_empty() {
            return;
        }
    }
}

/// Task writes kept in memory: each command runs on the tree, and its change replaces the files
/// it names in the tree.
pub struct MemoryWrites {
    pub tree: Mutex<WorkTree>,
    pub changes: Mutex<Vec<Change>>,
    /// `merge_is_ship` for every task.
    pub merge_is_ship: AtomicBool,
}

impl MemoryWrites {
    pub fn new(tree: WorkTree) -> Arc<Self> {
        Arc::new(Self {
            tree: Mutex::new(tree),
            changes: Mutex::default(),
            merge_is_ship: AtomicBool::new(true),
        })
    }

    pub fn leaf(&self) -> Task {
        self.tree.lock().unwrap().task_by_id(LEAF).unwrap().clone()
    }

    pub fn todo_states(&self) -> Vec<(String, TodoState)> {
        self.leaf()
            .file
            .unwrap()
            .todos
            .iter()
            .map(|todo| (todo.name.clone(), todo.state))
            .collect()
    }

    /// The leaf's history as `event: detail` by `by`.
    pub fn history(&self) -> Vec<(String, String)> {
        self.leaf()
            .file
            .unwrap()
            .history
            .iter()
            .map(|entry| {
                let text = match &entry.detail {
                    Some(detail) => format!("{}: {detail}", entry.event),
                    None => entry.event.clone(),
                };
                (text, entry.by.clone())
            })
            .collect()
    }

    pub fn edit_leaf(&self, edit: impl FnOnce(&mut TaskFile)) {
        let mut tree = self.tree.lock().unwrap();
        let leaf = task_mut(&mut tree.projects[0].task, LEAF).unwrap();
        edit(leaf.file.as_mut().unwrap());
    }
}

fn task_mut<'a>(task: &'a mut Task, id: &str) -> Option<&'a mut Task> {
    if task.id() == Some(id) {
        return Some(task);
    }
    task.children
        .iter_mut()
        .find_map(|child| task_mut(child, id))
}

fn task_by_dir<'a>(task: &'a mut Task, dir: &Path) -> Option<&'a mut Task> {
    if task.dir == dir {
        return Some(task);
    }
    task.children
        .iter_mut()
        .find_map(|child| task_by_dir(child, dir))
}

impl TaskWrites for MemoryWrites {
    fn tree(&self, _: &gpui::App) -> Option<Arc<WorkTree>> {
        Some(Arc::new(self.tree.lock().unwrap().clone()))
    }

    fn write(
        &self,
        ctx: Context,
        command: WriteCommand,
        _: &mut gpui::App,
    ) -> gpui::Task<Result<Change, WriteError>> {
        let mut tree = self.tree.lock().unwrap();
        let change = match command(&tree, &ctx) {
            Ok(change) => change,
            Err(refusal) => return gpui::Task::ready(Err(WriteError::Refused(refusal))),
        };
        for write in &change.writes {
            match write {
                Write::Task { dir, file } => {
                    let task = task_by_dir(&mut tree.projects[0].task, dir).unwrap();
                    task.file = Some(file.clone());
                }
                Write::Artifacts { dir, file } => {
                    let task = task_by_dir(&mut tree.projects[0].task, dir).unwrap();
                    task.artifacts = Some(file.clone());
                }
                other => panic!("unexpected write {other:?}"),
            }
        }
        self.changes.lock().unwrap().push(change.clone());
        gpui::Task::ready(Ok(change))
    }

    fn merge_is_ship(&self, task: &Task, _: &gpui::App) -> bool {
        task.file
            .as_ref()
            .and_then(|file| file.merge_is_ship)
            .unwrap_or_else(|| self.merge_is_ship.load(Ordering::SeqCst))
    }
}

/// The scripted runner, shared so a test can release its tries once the engine boxed it.
pub struct SharedRunner(pub Arc<Mutex<FakeRunner>>);

impl Runner for SharedRunner {
    fn start(
        &mut self,
        run: &str,
        definition: &bongos_workflow_model::Definition,
        key: &NodeKey,
        try_number: u32,
    ) -> Result<crate::process::ProcessRecord, bongos_workflow_model::Failure> {
        self.0
            .lock()
            .unwrap()
            .start(run, definition, key, try_number)
    }

    fn start_process(
        &mut self,
        run: &str,
        key: &NodeKey,
        try_number: u32,
        request: &crate::runtime::ProcessRequest,
    ) -> Result<crate::process::ProcessRecord, bongos_workflow_model::Failure> {
        self.0
            .lock()
            .unwrap()
            .start_process(run, key, try_number, request)
    }

    fn poll(&mut self) -> Vec<crate::runtime::Finish> {
        self.0.lock().unwrap().poll()
    }

    fn stop(&mut self, tries: &[crate::supervisor::TryRef]) {
        self.0.lock().unwrap().stop(tries)
    }

    fn merge_branch(
        &mut self,
        run: &str,
        join: &str,
        branch: &bongos_workflow_model::scheduler::Branch,
    ) -> Result<String, bongos_workflow_model::Failure> {
        self.0.lock().unwrap().merge_branch(run, join, branch)
    }
}

/// An engine over `world` with a scripted runner, task writes in memory and a merger that
/// records its requests.
pub struct Linked {
    pub engine: WorkflowEngine,
    pub runner: Arc<Mutex<FakeRunner>>,
    pub writes: Arc<MemoryWrites>,
    pub merges: Arc<Mutex<Vec<MergeRequest>>>,
}

pub fn linked(world: &World, runner: FakeRunner, cx: &mut TestAppContext) -> Linked {
    cx.update(|cx| {
        if !cx.has_global::<SettingsStore>() {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            WorkflowsSettings::register(cx);
        }
    });
    let worktrees = DirWorktrees {
        root: world.root.join("runs"),
        error: world.worktree_error.clone(),
    };
    let runner = Arc::new(Mutex::new(runner));
    let lifecycle = Lifecycle::new(
        Box::new(SharedRunner(runner.clone())) as EngineRunner,
        Box::new(worktrees),
        world.settings(),
    );
    let writes = MemoryWrites::new(world.tree.clone());
    let merges: Arc<Mutex<Vec<MergeRequest>>> = Arc::default();
    let recorded = merges.clone();
    let engine = WorkflowEngine::with_lifecycle(world.dirs.clone(), lifecycle)
        .with_task_writes(writes.clone())
        .with_merger(Arc::new(move |request: &MergeRequest| {
            recorded.lock().unwrap().push(request.clone());
            Ok::<String, MergeRefusal>("abc123".to_string())
        }));
    Linked {
        engine,
        runner,
        writes,
        merges,
    }
}

pub fn auto_runner() -> FakeRunner {
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner
}

impl Linked {
    pub fn start(&self, request: StartRequest, cx: &mut TestAppContext) -> String {
        let tree = self.writes.tree.lock().unwrap().clone();
        let run = cx
            .update(|cx| self.engine.start_in(request, &tree, cx))
            .unwrap();
        cx.run_until_parked();
        run
    }

    /// Ticks and publishes until two passes change nothing, letting settles finish.
    pub fn drive(&self, cx: &mut TestAppContext) {
        let mut quiet = 0;
        for _ in 0..100 {
            let changed = self.engine.lifecycle().tick();
            cx.update(|cx| self.engine.publish(cx));
            cx.run_until_parked();
            quiet = if changed { 0 } else { quiet + 1 };
            if quiet >= 2 {
                return;
            }
        }
    }

    /// Lets the tries in flight finish, then drives.
    pub fn release(&self, cx: &mut TestAppContext) {
        self.runner.lock().unwrap().release_all();
        self.drive(cx);
    }

    /// The nodes of `run` that finished, in order.
    pub fn finished(&self, run: &str) -> Vec<String> {
        let lifecycle = self.engine.lifecycle();
        lifecycle
            .state(run)
            .unwrap()
            .finished
            .iter()
            .map(|finished| finished.key.node.clone())
            .collect()
    }

    pub fn status(&self, run: &str) -> RunStatus {
        self.engine.lifecycle().status(run).unwrap()
    }

    pub fn open_gates(&self, run: &str) -> Vec<(String, String)> {
        let state = self.engine.lifecycle().state(run).unwrap();
        state
            .open_gates
            .iter()
            .map(|(key, question)| (key.node.clone(), question.clone()))
            .collect()
    }

    pub fn approve(&self, run: &str, gate: &str, cx: &mut TestAppContext) {
        cx.update(|cx| {
            self.engine
                .approve(&run.to_string(), &gate_key(gate), None, cx)
        })
        .unwrap();
        self.drive(cx);
    }
}

pub mod gates {
    use super::*;

    /// A fan-out whose branch `a` waits at a gate before it starts.
    pub const GATED_FAN: &str = r#"
    schema = 1
    name = "gatedfan"
    start = "split"

    [nodes.split]
    kind = "agent"
    prompt = "work.md"
    output = { summary = { type = "text" } }
    routes = [{ to = ["a", "b", "c"] }]

    [nodes.a]
    kind = "agent"
    prompt = "work.md"
    gate = { when = "before", question = "Go ahead?" }
    output = { summary = { type = "text" } }
    routes = [{ to = "gather" }]

    [nodes.b]
    kind = "agent"
    prompt = "work.md"
    output = { summary = { type = "text" } }
    routes = [{ to = "gather" }]

    [nodes.c]
    kind = "agent"
    prompt = "work.md"
    output = { summary = { type = "text" } }
    routes = [{ to = "gather" }]

    [nodes.gather]
    kind = "agent"
    prompt = "work.md"
    join = { wait = "all" }
    output = { summary = { type = "text" } }
    routes = [{ to = "done" }]

    [ends.done]
    kind = "success"
    "#;

    /// One node that waits at a gate before it starts.
    pub const GATED_ONE: &str = r#"
    schema = 1
    name = "gatedone"
    start = "work"

    [nodes.work]
    kind = "agent"
    prompt = "work.md"
    gate = { when = "before", question = "Go ahead?" }
    output = { summary = { type = "text" } }
    routes = [{ to = "done" }]

    [ends.done]
    kind = "success"
    "#;

    pub fn world() -> World {
        let world = World::new();
        write_definition(world.profile(), "gatedone", GATED_ONE);
        write_definition(world.profile(), "gatedfan", GATED_FAN);
        world
    }

    /// Starts `gatedfan` and runs until branch `a` holds at its gate while `b` and `c` run.
    pub fn at_the_gate(world: &World, lifecycle: &mut Lifecycle<FakeRunner>) -> String {
        let run = world.start(lifecycle, with_workflow("gatedfan")).unwrap();
        settle(lifecycle);
        // The split finishes; its three branches start, `a` stopping at its gate.
        lifecycle.runtime_mut().runner_mut().release_all();
        settle(lifecycle);
        run
    }
}

pub mod run_view {
    use super::*;

    pub const GATED: &str = r#"
    schema = 1
    name = "gated"
    start = "work"

    [nodes.work]
    kind = "agent"
    prompt = "work.md"
    gate = { when = "before", question = "Go ahead?" }
    output = { summary = { type = "text" } }
    routes = [{ to = "done" }]

    [ends.done]
    kind = "success"
    "#;

    pub fn world() -> World {
        let world = World::new();
        write_definition(world.profile(), "gated", GATED);
        world
    }

    pub fn engine_of(world: &World, cx: &mut TestAppContext) -> WorkflowEngine {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            WorkflowsSettings::register(cx);
        });
        let worktrees = DirWorktrees {
            root: world.root.join("runs"),
            error: world.worktree_error.clone(),
        };
        let lifecycle = Lifecycle::new(
            Box::new(FakeRunner::new()) as EngineRunner,
            Box::new(worktrees),
            world.settings(),
        );
        WorkflowEngine::with_lifecycle(world.dirs.clone(), lifecycle)
    }

    pub fn start(
        engine: &WorkflowEngine,
        world: &World,
        workflow: &str,
        cx: &mut TestAppContext,
    ) -> String {
        let run = cx
            .update(|cx| engine.start_in(with_workflow(workflow), &world.tree, cx))
            .unwrap();
        for _ in 0..4 {
            engine.lifecycle().tick();
            cx.update(|cx| engine.publish(cx));
        }
        run
    }
}
