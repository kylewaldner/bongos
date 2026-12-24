//! A real project repository in a temporary directory, the graph edits approval hook over runs
//! the tests make live, and runs of the engine runtime over the scripted runner whose graph edits
//! land through [`GraphEdits`].

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bongos_project_repo::{
    ApprovalHook, ApprovalHooks, ApprovalInput, ApprovalOpinion, AuthoritySystem,
    EngineEnvironment, FetchedMain, Git, HandoffSide, Identity, LandingEvent, LandingRoute,
    LocalAuthority, Location, MAIN_BRANCH, Missing, ProjectRepo, RefreshReport, RemoteLanding,
    RemoteLock, RemoteLockGuard, RemoteMain, SharedLocks, SharedWrites, StateApplyHooks,
    StateError, StateHandle, StateStore,
};
use bongos_project_repo_model::authority::{AuthorityRecord, EngineId, Provenance, RetryPolicy};
use bongos_project_repo_model::checks::LiveSource;
use bongos_project_repo_model::{TaskStateRecord, TodoStateRecord};
use bongos_workflow::graph_edits::{
    GraphEditReceipt, GraphEditRequest, GraphEditSink as _, RunEndRequest, SubmittedChange,
    SubmittedNote, last_key, rebalance_verified, run_end_batches, run_end_failure,
};
use bongos_workflow::runtime::fake::FakeRunner;
use bongos_workflow::runtime::{GraphEditSubmission, RunSpec, Runtime, Settlement};
use bongos_workflow_model::{Definition, Limits, NodeKey, RunState, parse};
use chrono::{DateTime, Utc};
use futures::StreamExt as _;
use futures::channel::mpsc::UnboundedReceiver;
use futures::executor::block_on;
use gpui::{Task, TestAppContext};
use serde_json::Value;
use tempfile::TempDir;

use crate::edits::{GRAPH_NAMESPACE, GraphEdits, OpenProject};
use crate::scope_hook::{GraphEditsScope, GraphRun, RunLookup, confirmed_key};

pub const PROJECT_ID: &str = "project-1";
pub const PROJECT_TITLE: &str = "Invoicing";
/// The task the runs work on.
pub const RUN_TASK: &str = "run";

pub fn task_toml(id: &str, goal: &str, extra: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"other\"\ncreated = 2026-01-01T10:00:00Z\n{extra}"
    )
}

/// A fixed clock.
pub fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-03-01T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

/// The project repository of the tests inside `root`: the top group `top`, the run's task `run`
/// (with the todo `plan`) holding the children `a`, `b` (after `a`) and the leaf `c` (with the
/// todo `plan`), and `other`.
/// Committed on `main`, with its state store open for writing.
pub fn project(root: &TempDir) -> ProjectRepo {
    project_with(root, &[])
}

/// [`project`] with `extra` (paths under `definitions/` and their text) in its first commit.
pub fn project_with(root: &TempDir, extra: &[(&str, &str)]) -> ProjectRepo {
    project_in(root, "project", PROJECT_ID, PROJECT_TITLE, extra)
}

/// The project repository `id` titled `title` in the folder `name` of `root`, with the tasks of
/// [`project`] and `extra`. Person approvals are signed with the fake test key, which it trusts.
pub fn project_in(
    root: &TempDir,
    name: &str,
    id: &str,
    title: &str,
    extra: &[(&str, &str)],
) -> ProjectRepo {
    project_with_links(root, name, id, title, extra, &[])
}

/// [`project_in`] with the symlinks `links` (a path under `definitions/` and the link's target)
/// in its first commit, after the files of `extra`.
pub fn project_with_links(
    root: &TempDir,
    name: &str,
    id: &str,
    title: &str,
    extra: &[(&str, &str)],
    links: &[(&str, &str)],
) -> ProjectRepo {
    let folder = root.path().join(name);
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let location = Location {
        id: id.to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    };
    let definitions = location.repository.join("definitions");
    let mut files = vec![
        (
            "project.toml".to_string(),
            format!("schema = 1\nid = \"{id}\"\ntitle = \"{title}\"\n"),
        ),
        ("task.toml".to_string(), task_toml("top", "Invoicing", "")),
        (
            "tasks/run/task.toml".to_string(),
            task_toml(
                RUN_TASK,
                "Plan the export",
                "[[todos]]\nid = \"t-plan\"\nname = \"plan\"\n",
            ),
        ),
        (
            "tasks/run/tasks/a/task.toml".to_string(),
            task_toml("a", "Goal a", ""),
        ),
        (
            "tasks/run/tasks/b/task.toml".to_string(),
            task_toml(
                "b",
                "Goal b",
                "after = [{ task = \"a\", unblock = \"merged\" }]\n",
            ),
        ),
        (
            "tasks/run/tasks/c/task.toml".to_string(),
            task_toml("c", "Goal c", "[[todos]]\nid = \"t-c\"\nname = \"plan\"\n"),
        ),
        (
            "tasks/other/task.toml".to_string(),
            task_toml("other", "Goal other", ""),
        ),
    ];
    files.extend(
        extra
            .iter()
            .map(|(path, text)| (path.to_string(), text.to_string())),
    );
    for (path, text) in files {
        let path = definitions.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    for (path, target) in links {
        let path = definitions.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(target, path).unwrap();
    }
    std::fs::create_dir_all(&location.files).unwrap();
    let git = Git::locate().expect("git is installed").isolated();
    block_on(async {
        git.init_repo(&location.repository, MAIN_BRANCH)
            .await
            .unwrap();
        git.commit_all(&location.repository, "create", &Identity::default())
            .await
            .unwrap();
    });
    let writer =
        Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap());
    bongos_project_repo::test_signer::with_test_signer(
        ProjectRepo::new(location, git).with_state(StateHandle::Writer(writer)),
    )
}

/// Marks `task` started: it has a branch.
pub fn mark_started(repo: &ProjectRepo, task: &str) {
    let writer = repo.state().and_then(|state| state.writer()).unwrap();
    writer
        .transact(|tx| {
            tx.set_task(
                task,
                TaskStateRecord {
                    branch: Some(format!("work/{task}")),
                    ..TaskStateRecord::default()
                },
            )
        })
        .unwrap();
}

/// Marks the todo `todo` of `task` started, as a run's start does.
pub fn mark_todo_started(repo: &ProjectRepo, task: &str, todo: &str) {
    let writer = repo.state().and_then(|state| state.writer()).unwrap();
    writer
        .transact(|tx| {
            tx.set_task(
                task,
                TaskStateRecord {
                    todos: vec![TodoStateRecord {
                        id: Some(todo.to_string()),
                        state: bongos_work_model::TodoState::Open,
                        started: Some(bongos_work_model::now()),
                    }],
                    ..TaskStateRecord::default()
                },
            )
        })
        .unwrap();
}

/// The definition hash every run of the worlds records.
pub const HASH: &str = "hash-1";

/// The runs the worlds' approval hook finds live in "this process", by id.
#[derive(Clone, Default)]
pub struct FakeRuns(pub Arc<Mutex<BTreeMap<String, GraphRun>>>);

impl FakeRuns {
    pub fn add(&self, id: &str, run: GraphRun) {
        self.0.lock().unwrap().insert(id.to_string(), run);
    }

    /// Changes the run `id` with `change`.
    pub fn update(&self, id: &str, change: impl FnOnce(&mut GraphRun)) {
        change(self.0.lock().unwrap().get_mut(id).expect("a live run"));
    }
}

impl RunLookup for FakeRuns {
    fn run(&self, run: &str) -> Option<GraphRun> {
        self.0.lock().unwrap().get(run).cloned()
    }
}

/// A live run of `definition` in `repo` on the task `task`, of the profile layer: its declaration
/// is its own copy.
pub fn profile_run(definition: &Definition, repo: &ProjectRepo, task: &str) -> GraphRun {
    GraphRun {
        workflow: definition.name.clone(),
        layer: "profile".to_string(),
        run_task: Some(task.to_string()),
        definition_hash: HASH.to_string(),
        definition_commit: None,
        ended: false,
        copy: definition.clone(),
        project: Some(repo.clone()),
    }
}

/// Writes the confirmation a person's Enter in a summary writes: the graph edits of the
/// definition hashed `hash` may land in `target`, into `run_repo`'s state.
pub fn confirm(run_repo: &ProjectRepo, hash: &str, target: &str) {
    let writer = run_repo.state().and_then(|state| state.writer()).unwrap();
    let mut row = toml::Table::new();
    row.insert("by".to_string(), "Sam".into());
    row.insert("at".to_string(), "2026-03-01T10:00:00Z".into());
    writer
        .transact(|tx| {
            tx.kv(GRAPH_NAMESPACE)
                .put(&confirmed_key(hash, target), toml::Value::Table(row))
        })
        .unwrap();
}

/// The approval hook of graph edits over `runs`, always on.
pub fn scope_hook(runs: &FakeRuns) -> Arc<GraphEditsScope> {
    Arc::new(GraphEditsScope::new(Arc::new(runs.clone()), || true))
}

/// A hook of no rule that holds every change for a person until it is opened.
pub struct HoldHook {
    pub open: Arc<AtomicBool>,
}

impl ApprovalHook for HoldHook {
    fn name(&self) -> &str {
        "graph-edits-test"
    }

    fn judge(&self, _input: &ApprovalInput) -> ApprovalOpinion {
        if self.open.load(Ordering::SeqCst) {
            ApprovalOpinion::NoOpinion
        } else {
            ApprovalOpinion::NeedsPerson("the test holds the change".to_string())
        }
    }
}

/// How a world approves the workflow changes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    /// The graph edits hook, whose runs are profile runs a person confirmed for the project.
    Hook,
    /// The graph edits hook, behind a hold until [`World::open_hook`].
    ClosedHook,
    /// No hook: every workflow change waits for a person.
    Person,
}

/// A planning workflow: `plan` returns a `graph_edits` field, then `write` runs.
pub fn definition(scope: &str) -> Definition {
    parse(&planner_text(scope, "")).expect("the planner parses")
}

/// The `workflow.toml` of the planner of [`definition`], with `more` in its `[graph_edits]`.
pub fn planner_text(scope: &str, more: &str) -> String {
    format!(
        r#"
schema = 1
name = "planner"
start = "plan"

[graph_edits]
scope = "{scope}"
{more}

[nodes.plan]
kind = "agent"
output = {{ edits = {{ type = "graph_edits" }}, summary = {{ type = "text" }} }}
routes = [{{ to = "write" }}]

[nodes.write]
kind = "agent"
output = {{ summary = {{ type = "text" }} }}
routes = [{{ to = "done" }}]

[ends.done]
kind = "success"
"#
    )
}

/// A sink over `projects`, reading the fixed clock.
fn sink_over(projects: &[OpenProject]) -> Rc<GraphEdits> {
    let projects = projects.to_vec();
    Rc::new(GraphEdits::new(Rc::new(move |_| projects.clone())).with_clock(Rc::new(now)))
}

/// A workflow that lands its graph edits at its end: `plan`, `refine` and `write` run in turn,
/// each returning a `graph_edits` field `edits`.
pub fn run_end_definition() -> Definition {
    parse(
        r#"
schema = 1
name = "replanner"
start = "plan"

[graph_edits]
scope = "own-subtree"
land_at = "run-end"

[nodes.plan]
kind = "agent"
output = { edits = { type = "graph_edits" } }
routes = [{ to = "refine" }]

[nodes.refine]
kind = "agent"
output = { edits = { type = "graph_edits" } }
routes = [{ to = "write" }]

[nodes.write]
kind = "agent"
output = { edits = { type = "graph_edits" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#,
    )
    .expect("the replanner parses")
}

/// A workflow that lands at its end and whose one node returns no graph edits.
pub fn run_end_without_edits() -> Definition {
    parse(
        r#"
schema = 1
name = "quiet"
start = "plan"

[graph_edits]
scope = "own-subtree"
land_at = "run-end"

[nodes.plan]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#,
    )
    .expect("the quiet workflow parses")
}

/// The repository, the runtime over the scripted runner, and the sink.
pub struct World {
    pub root: TempDir,
    pub repo: ProjectRepo,
    pub runtime: Runtime<FakeRunner>,
    pub sink: Rc<GraphEdits>,
    /// The task the runs work on.
    pub run_task: String,
    hook_open: Arc<AtomicBool>,
    /// The runs the approval hook finds live: every run added.
    pub runs: FakeRuns,
    next_run: u32,
    /// What the sink told of each submission, not yet recorded. The sink is answered at once
    /// that the record has it; [`World::record_submitted`] records it.
    pending_notes: Rc<RefCell<Vec<(String, NodeKey, SubmittedChange)>>>,
    /// The open projects the sink reads.
    projects: Vec<OpenProject>,
    /// Every run added, to load again at a restart.
    specs: Vec<RunSpec>,
    /// The changes run-end landings made, `(run, change id)`, not yet recorded as `Ending`.
    endings: Rc<RefCell<Vec<(String, String)>>>,
    /// How many more times a run-end landing finds its attempt current (`RunEndRequest::current`)
    /// before it finds it stopped; unbounded by default.
    pub current_checks: Rc<Cell<usize>>,
}

impl World {
    pub fn new(cx: &mut TestAppContext, approval: Approval) -> Self {
        Self::with_files(cx, approval, &[])
    }

    /// A world whose project has `extra` (paths under `definitions/` and their text) on master.
    pub fn with_files(cx: &mut TestAppContext, approval: Approval, extra: &[(&str, &str)]) -> Self {
        cx.executor().allow_parking();
        let root = TempDir::new().unwrap();
        let repo = project_with(&root, extra);
        let hook_open = Arc::new(AtomicBool::new(approval == Approval::Hook));
        let projects = vec![OpenProject {
            repo: repo.clone(),
            title: PROJECT_TITLE.to_string(),
        }];
        let sink = sink_over(&projects);
        let runs = FakeRuns::default();
        cx.update(|cx| {
            if approval != Approval::Person {
                ApprovalHooks::register(scope_hook(&runs), cx);
                ApprovalHooks::register(
                    Arc::new(HoldHook {
                        open: hook_open.clone(),
                    }),
                    cx,
                );
                confirm(&repo, HASH, PROJECT_ID);
            }
            repo.use_registered_checks(cx);
        });
        let mut runtime = Runtime::new(Limits::default(), FakeRunner::new());
        runtime.runner_mut().auto_finish = true;
        runtime.set_graph_edits(true);
        Self {
            root,
            repo,
            runtime,
            sink,
            run_task: RUN_TASK.to_string(),
            hook_open,
            runs,
            next_run: 0,
            pending_notes: Rc::default(),
            projects,
            specs: Vec::new(),
            endings: Rc::default(),
            current_checks: Rc::new(Cell::new(usize::MAX)),
        }
    }

    /// A world whose runtime holds a succeeded end for the engine, as the app's does: a run that
    /// lands at its end reaches it through [`World::before_end`].
    pub fn holding_ends(cx: &mut TestAppContext, approval: Approval) -> Self {
        let mut world = Self::new(cx, approval);
        world.runtime.hold_success(true);
        world
    }

    /// Adds a run of `definition` with the results already scripted. Its id is a UUID v7.
    pub fn add_scripted_run(&mut self, definition: Definition) -> String {
        self.next_run += 1;
        let id = format!("01900000-0000-7000-8000-{:012}", self.next_run);
        self.runs
            .add(&id, profile_run(&definition, &self.repo, &self.run_task));
        let spec = RunSpec {
            id: id.clone(),
            definition,
            attempt_dir: self.root.path().join("runs").join(&id).join("1"),
            loop_bound: 20,
        };
        self.specs.push(spec.clone());
        self.runtime.add(spec).unwrap();
        id
    }

    /// Stages the graph edits of every node through the sink and runs on; the runs held at their
    /// succeeded end.
    pub async fn drive_to_end(&mut self, cx: &mut TestAppContext) -> Vec<String> {
        self.drive(cx).await;
        self.runtime.take_settling()
    }

    /// What the engine does for `run`, held at its succeeded end: appends `Ending` and asks the
    /// sink to land the run's staged graph edits. A change it makes is recorded at
    /// [`World::record_endings`].
    pub fn before_end(
        &mut self,
        run: &str,
        cx: &mut TestAppContext,
    ) -> gpui::Task<Result<(), String>> {
        self.before_end_of(run, 1, cx)
    }

    /// [`World::before_end`] of attempt `attempt` of `run`.
    pub fn before_end_of(
        &mut self,
        run: &str,
        attempt: u32,
        cx: &mut TestAppContext,
    ) -> gpui::Task<Result<(), String>> {
        self.runtime.begin_ending(run).unwrap();
        let definition = self.runtime.definition(run).unwrap().clone();
        let state = self.state(run);
        let endings = self.endings.clone();
        let recorded_run = run.to_string();
        let request = RunEndRequest {
            run_id: run.to_string(),
            attempt,
            workflow: definition.name.clone(),
            run_project: Some(PROJECT_ID.to_string()),
            run_task: self.run_task.clone(),
            decl: definition.graph_edits.clone(),
            definition_hash: "hash-1".to_string(),
            layer: "project".to_string(),
            last_key: last_key(&state),
            change_id: state.ending.clone().flatten(),
            earlier_changes: state.ending_changes.clone(),
            batches: run_end_batches(&definition, &state),
            verified: rebalance_verified(&definition, &state),
            record_change: Box::new(move |change_id, _| {
                endings
                    .borrow_mut()
                    .push((recorded_run, change_id.to_string()));
                Ok(())
            }),
            current: {
                let checks = self.current_checks.clone();
                Box::new(move |_| {
                    let left = checks.get();
                    checks.set(left.saturating_sub(1));
                    left > 0
                })
            },
        };
        let sink = self.sink.clone();
        cx.update(|cx| sink.before_end(request, cx))
    }

    /// Appends the `Ending` of each change a run-end landing made.
    pub fn record_endings(&mut self) {
        for (run, change_id) in self.endings.borrow_mut().drain(..) {
            self.runtime.record_ending(&run, &change_id).unwrap();
        }
    }

    /// Settles `run` as the engine does with what `before_end` gave: ended succeeded, or failed
    /// at its last key with the cause.
    pub fn settle_end(&mut self, run: &str, landed: Result<(), String>) {
        self.record_endings();
        let settlement = match landed {
            Ok(()) => Settlement::Succeed,
            Err(cause) => Settlement::Fail(run_end_failure(&self.state(run), &cause)),
        };
        self.runtime.settle(run, settlement).unwrap();
        self.runtime.tick();
    }

    /// The process quits and starts again: a new runtime loads every run from its log, and a new
    /// sink serves it. The landings of the old process are gone with it.
    pub fn restart(&mut self) {
        self.runtime.quit();
        let mut runtime = Runtime::new(Limits::default(), FakeRunner::new());
        runtime.runner_mut().auto_finish = true;
        runtime.set_graph_edits(true);
        runtime.hold_success(true);
        for result in runtime.load_all(self.specs.clone()).unwrap() {
            result.unwrap();
        }
        self.runtime = runtime;
        self.sink = sink_over(&self.projects);
        self.endings.borrow_mut().clear();
    }

    /// 48's handover of `run` to the process `to_pid`, as the engine does it: `HandedOver`, the
    /// run leaves this runtime and the sink drops its landing here; then the other process loads
    /// every run from its log with a sink of its own.
    pub fn hand_over(&mut self, run: &str, to_pid: u32, cx: &mut TestAppContext) {
        self.runtime.hand_over_runs(to_pid, &[run.to_string()]);
        assert!(self.runtime.unload(run));
        let sink = self.sink.clone();
        cx.update(|cx| sink.run_handed_over(run, cx));
        let mut runtime = Runtime::new(Limits::default(), FakeRunner::new());
        runtime.runner_mut().auto_finish = true;
        runtime.set_graph_edits(true);
        runtime.hold_success(true);
        for result in runtime.load_all(self.specs.clone()).unwrap() {
            result.unwrap();
        }
        self.runtime = runtime;
        self.new_sink();
    }

    /// A new sink over the same projects, as a new process has: the landings of the old one are
    /// gone with it.
    pub fn new_sink(&mut self) {
        self.sink = sink_over(&self.projects);
        self.endings.borrow_mut().clear();
    }

    /// `workflow: restart` of `run`, as the engine does it: the attempt is cancelled, the sink is
    /// told it stopped, and the run starts over as attempt `attempt` with the same id and no
    /// earlier results.
    pub fn restart_run(&mut self, run: &str, attempt: u32, cx: &mut TestAppContext) {
        self.runtime.cancel(run).unwrap();
        let sink = self.sink.clone();
        cx.update(|cx| sink.run_stopped(run, cx));
        self.runtime.remove(run);
        let mut spec = self
            .specs
            .iter()
            .find(|spec| spec.id == run)
            .cloned()
            .expect("the run was added");
        spec.attempt_dir = self
            .root
            .path()
            .join("runs")
            .join(run)
            .join(attempt.to_string());
        self.specs.retain(|earlier| earlier.id != run);
        self.specs.push(spec.clone());
        self.runtime.add(spec).unwrap();
    }

    pub fn open_hook(&self) {
        self.hook_open.store(true, Ordering::SeqCst);
    }

    /// Adds a run of `definition` whose `plan` node returns `edits` (a batch) as its
    /// `graph_edits` field. Its id is a UUID v7.
    pub fn add_run(&mut self, definition: Definition, edits: Value) -> String {
        self.next_run += 1;
        let id = format!("01900000-0000-7000-8000-{:012}", self.next_run);
        let attempt_dir: PathBuf = self.root.path().join("runs").join(&id).join("1");
        self.runs
            .add(&id, profile_run(&definition, &self.repo, &self.run_task));
        self.runtime.runner_mut().script(
            "plan",
            serde_json::json!({ "edits": edits, "summary": "planned" }),
        );
        let spec = RunSpec {
            id: id.clone(),
            definition,
            attempt_dir,
            loop_bound: 20,
        };
        self.specs.push(spec.clone());
        self.runtime.add(spec).unwrap();
        id
    }

    /// Ticks until the runtime holds a key for its graph edits or nothing changes; the fields to
    /// submit.
    pub fn tick_to_submissions(&mut self) -> Vec<GraphEditSubmission> {
        let mut submissions = Vec::new();
        for _ in 0..20 {
            let changed = self.runtime.tick();
            submissions.extend(self.runtime.take_graph_edit_submissions());
            if !submissions.is_empty() || !changed {
                break;
            }
        }
        submissions
    }

    /// The request the engine makes of `submission`.
    pub fn request(&self, submission: GraphEditSubmission) -> GraphEditRequest {
        let definition = self.runtime.definition(&submission.run).unwrap();
        let submitted_since_finish = self
            .runtime
            .state(&submission.run)
            .and_then(|state| state.graph_edits_since_finish.get(&submission.key).cloned())
            .unwrap_or_default()
            .into_iter()
            .map(|(_, change_id)| change_id)
            .collect();
        GraphEditRequest {
            run_id: submission.run,
            attempt: 1,
            node: submission.key,
            field: submission.field,
            workflow: definition.name.clone(),
            run_project: Some(PROJECT_ID.to_string()),
            run_task: self.run_task.clone(),
            decl: definition.graph_edits.clone(),
            definition_hash: "hash-1".to_string(),
            layer: "project".to_string(),
            batch: submission.batch,
            land_at: definition
                .graph_edits
                .as_ref()
                .map_or(bongos_workflow_model::definition::LandAt::Step, |decl| {
                    decl.land_at
                }),
            refs: submission.refs,
            earlier: submission.earlier,
            earlier_nodes: submission.earlier_nodes,
            submitted_since_finish,
            submitted: None,
        }
    }

    /// Hands `submission` to the sink, as the engine does: the sink is told the submission is
    /// recorded once the change is made (it is recorded at [`World::record_submitted`]). The
    /// receipt, once the landing ended.
    pub fn submit(
        &mut self,
        submission: GraphEditSubmission,
        cx: &mut TestAppContext,
    ) -> gpui::Task<GraphEditReceipt> {
        let mut request = self.request(submission);
        let (sender, receiver) = futures::channel::oneshot::channel::<SubmittedNote>();
        request.submitted = Some(sender);
        let run = request.run_id.clone();
        let key = request.node.clone();
        let notes = self.pending_notes.clone();
        cx.foreground_executor()
            .spawn(async move {
                if let Ok(note) = receiver.await {
                    notes.borrow_mut().push((run, key, note.change));
                    note.recorded.send(Ok(())).ok();
                }
            })
            .detach();
        let sink = self.sink.clone();
        cx.update(|cx| sink.submit(request, cx))
    }

    /// Records the submissions the sink told of so far ([`Runtime::graph_edits_submitted`]).
    pub fn record_submitted(&mut self) {
        for (run, key, change) in self.pending_notes.borrow_mut().drain(..) {
            self.runtime
                .graph_edits_submitted(&run, &key, &change.project, &change.change_id)
                .ok();
        }
    }

    /// Ends the hold of `key` of `run` with `receipt` and ticks on.
    pub fn end(&mut self, run: &str, key: &NodeKey, receipt: GraphEditReceipt) {
        self.record_submitted();
        assert!(self.runtime.graph_edits_ended(run, key, receipt));
        self.runtime.tick();
    }

    /// Runs `run` until it holds no key for its graph edits: each field is submitted and its
    /// receipt awaited. The receipts in order.
    pub async fn drive(&mut self, cx: &mut TestAppContext) -> Vec<GraphEditReceipt> {
        let mut receipts = Vec::new();
        loop {
            let submissions = self.tick_to_submissions();
            if submissions.is_empty() {
                break;
            }
            for submission in submissions {
                let (run, key) = (submission.run.clone(), submission.key.clone());
                let receipt = self.submit(submission, cx).await;
                self.end(&run, &key, receipt.clone());
                receipts.push(receipt);
            }
        }
        // The rest of the run goes on.
        for _ in 0..20 {
            if !self.runtime.tick() {
                break;
            }
        }
        receipts
    }

    pub fn state(&self, run: &str) -> RunState {
        self.runtime.state(run).unwrap()
    }
}

/// The landing events of `repo` until `until` holds for one; the matching event.
pub async fn wait_for_event(
    events: &mut UnboundedReceiver<(String, LandingEvent)>,
    until: impl Fn(&str, &LandingEvent) -> bool,
) -> (String, LandingEvent) {
    loop {
        let (change_id, event) = events.next().await.expect("the landing events go on");
        if until(&change_id, &event) {
            return (change_id, event);
        }
    }
}

/// `git` output in the repository.
pub fn git(repo: &ProjectRepo, args: &[&str]) -> String {
    block_on(repo.git().run(&repo.location().repository, args)).unwrap()
}

/// The text of `definitions/<path>` at `main`, `None` when it has none.
pub fn file_at_main(repo: &ProjectRepo, path: &str) -> Option<String> {
    let path = format!("definitions/{path}");
    if git(repo, &["ls-tree", "--name-only", MAIN_BRANCH, "--", &path]).is_empty() {
        return None;
    }
    Some(git(repo, &["show", &format!("{MAIN_BRANCH}:{path}")]))
}

/// The ids by ref a receipt says the creates got.
pub fn created(receipt: &GraphEditReceipt) -> BTreeMap<String, String> {
    match receipt {
        GraphEditReceipt::Landed { created, .. } | GraphEditReceipt::Staged { created, .. } => {
            created.clone()
        }
        GraphEditReceipt::Refused { .. } => BTreeMap::new(),
    }
}

/// A remote main kept in a bare repository: the landing takes the lock at once, fetches the
/// remote main into the project's repository, and pushes under a lease on what it fetched. The
/// next `failing_pushes` pushes fail as an unreachable remote would.
pub struct BareRemote {
    pub git: Git,
    pub repository: PathBuf,
    pub bare: PathBuf,
    pub failing_pushes: AtomicUsize,
}

impl BareRemote {
    pub fn run(&self, directory: &Path, args: &[&str]) -> Result<String, StateError> {
        block_on(self.git.run(directory, args))
            .map_err(|error| StateError::RemoteUnreachable(error.to_string()))
    }

    /// The remote main, `None` while it has none.
    pub fn main(&self) -> Option<String> {
        self.run(
            &self.bare,
            &["rev-parse", "--verify", "-q", "refs/heads/main"],
        )
        .ok()
        .map(|text| text.trim().to_string())
    }

    /// A bare remote at `bare` holding `repo`'s main, which `repo` lands on from now on as the
    /// engine `engine`.
    pub fn serve(repo: &ProjectRepo, bare: PathBuf, engine: &str) -> Arc<BareRemote> {
        std::fs::create_dir(&bare).unwrap();
        let remote = Arc::new(BareRemote {
            git: repo.git().clone(),
            repository: repo.location().repository.clone(),
            bare,
            failing_pushes: AtomicUsize::new(0),
        });
        remote
            .run(&remote.bare, &["init", "--bare", "-q", "."])
            .unwrap();
        let url = remote.bare.to_string_lossy().to_string();
        remote
            .run(
                &remote.repository,
                &["push", "-q", &url, "main:refs/heads/main"],
            )
            .unwrap();
        repo.use_authority(Arc::new(RemoteMainAuthority {
            local: LocalAuthority::new(EngineId::new(engine).unwrap(), AuthorityRecord::default()),
            remote: remote.clone(),
        }));
        remote
    }
}

/// What the remote's task refs say is started: nothing.
struct NothingStarted;

impl LiveSource for NothingStarted {
    fn name(&self) -> &str {
        "none"
    }

    fn started(&self, _task_id: &str) -> bool {
        false
    }
}

impl RemoteLanding for BareRemote {
    fn lock(
        &self,
        _main: &RemoteMain,
        _limit: std::time::Duration,
    ) -> Task<Result<RemoteLock, StateError>> {
        Task::ready(Ok(RemoteLock::Taken(RemoteLockGuard::new(|| {
            Task::ready(())
        }))))
    }

    fn fetch(&self, _main: &RemoteMain) -> Task<Result<FetchedMain, StateError>> {
        let bare = self.bare.to_string_lossy().to_string();
        let fetched = self
            .run(
                &self.repository,
                &[
                    "fetch",
                    "-q",
                    &bare,
                    "+refs/heads/main:refs/bongos-test/remote-main",
                ],
            )
            .and_then(|_| {
                self.run(
                    &self.repository,
                    &["rev-parse", "refs/bongos-test/remote-main"],
                )
            });
        Task::ready(fetched.map(|main| FetchedMain {
            main: Some(main.trim().to_string()),
            live: Arc::new(NothingStarted),
        }))
    }

    fn push(
        &self,
        _main: &RemoteMain,
        commit: &str,
        expected: Option<&str>,
    ) -> Task<Result<(), StateError>> {
        let failing = self
            .failing_pushes
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        if failing {
            return Task::ready(Err(StateError::RemoteUnreachable(
                "the remote is unreachable".to_string(),
            )));
        }
        let bare = self.bare.to_string_lossy().to_string();
        let lease = format!(
            "--force-with-lease=refs/heads/main:{}",
            expected.unwrap_or_default()
        );
        let pushed = self
            .run(
                &self.repository,
                &[
                    "push",
                    "-q",
                    &lease,
                    &bare,
                    &format!("{commit}:refs/heads/main"),
                ],
            )
            .map(|_| ());
        Task::ready(pushed)
    }

    fn retry(&self) -> RetryPolicy {
        RetryPolicy::default()
    }

    fn pause(&self, _retries: u32) -> Task<()> {
        Task::ready(())
    }
}

/// An authority whose main lives on a [`BareRemote`], the rest the local authority's.
pub struct RemoteMainAuthority {
    pub local: LocalAuthority,
    pub remote: Arc<BareRemote>,
}

impl AuthoritySystem for RemoteMainAuthority {
    fn engine_id(&self) -> &EngineId {
        self.local.engine_id()
    }

    fn record(&self) -> &AuthorityRecord {
        self.local.record()
    }

    fn sentence(&self) -> String {
        "main kept on a remote".to_string()
    }

    fn shared(&self) -> SharedWrites {
        self.local.shared()
    }

    fn landing(&self) -> LandingRoute {
        LandingRoute::Remote(self.remote.clone())
    }

    fn locks(&self) -> Option<Arc<dyn SharedLocks>> {
        None
    }

    fn provenance(&self, namespace: &str) -> Provenance {
        self.local.provenance(namespace)
    }

    fn approvals_here(&self) -> bool {
        self.local.approvals_here()
    }

    fn readiness(&self, env: &EngineEnvironment) -> Task<Vec<Missing>> {
        self.local.readiness(env)
    }

    fn refresh(&self) -> Task<anyhow::Result<RefreshReport>> {
        self.local.refresh()
    }

    fn handoff(&self) -> Arc<dyn HandoffSide> {
        self.local.handoff()
    }
}
