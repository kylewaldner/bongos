//! Tests of the start dialog: its rows, `None, just review` skipping `prepare`, a workflow
//! starting through the engine (over the scripted runner), the review worktree moving only when it
//! is clean and at the head recorded at its last move, and the four promises around a start that
//! cannot happen. Worktrees are real git worktrees of a temporary repository; no run starts a
//! process.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use bongos_work::REVIEW_HEAD_FILE;
use bongos_work::WriteError;
use bongos_work_model::commands::{Change, Context as WorkContext, Write};
use bongos_work_model::store::{Project, Task, WorkTree};
use bongos_work_model::{Kind, TaskFile, Todo, TodoState};
use bongos_workflow::lifecycle::{Lifecycle, RunWorktrees};
use bongos_workflow::runtime::fake::FakeRunner;
use bongos_workflow::task_link::{TaskWrites, WriteCommand};
use bongos_workflow::worktrees::{RunWorktree, TaskCheckout, WorktreeError};
use bongos_workflow::{EngineRunner, StartRequest, WorkflowEngine, WorkflowsSettings};
use bongos_workflow_model::LayerDirs;
use bongos_workflow_model::layers::DEFINITION_FILE;
use gpui::BorrowAppContext as _;
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::settings::ReviewSettings;
use crate::start_dialog::{
    NONE_LABEL, Row, StartDialog, StartInput, Started, WorktreeCheck, WorktreeMove, check_worktree,
    move_back, move_worktree, rows,
};
use crate::store::PrData;
use crate::store_tests::pull_request;

pub(crate) const TASK: &str = "review-leaf";
const CONFIGURED: [&str; 3] = ["explain PR", "PR risk findings", "full PR review"];
/// The workflow a test adds to `review.workflows` after the three defaults.
const DIAGRAM_WORKFLOW: &str = "explain and diagram PR";

const DEFINITION: &str = r#"
schema = 1
name = "NAME"
start = "work"

[nodes.work]
kind = "agent"
prompt = "work.md"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

fn git(config: &Path, dir: &Path, args: &[&str]) -> String {
    let output = smol::block_on(
        util::command::new_command("git")
            .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", config)
            .env("GIT_CONFIG_SYSTEM", config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output(),
    )
    .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A repository with two commits on `main` and a linked worktree `review-2` at the first, with
/// the head recorded as a review start records it.
pub(crate) struct Repo {
    _temp: TempDir,
    config: PathBuf,
    pub(crate) worktree: PathBuf,
    pub(crate) first: String,
    pub(crate) second: String,
}

impl Repo {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let config = root.join("gitconfig");
        fs::write(&config, "").unwrap();
        let main = root.join("main");
        fs::create_dir_all(&main).unwrap();
        git(&config, &main, &["init", "-q"]);
        fs::write(main.join("a.txt"), "one\n").unwrap();
        git(&config, &main, &["add", "a.txt"]);
        git(&config, &main, &["commit", "-q", "-m", "first"]);
        let first = git(&config, &main, &["rev-parse", "HEAD"]);
        fs::write(main.join("a.txt"), "two\n").unwrap();
        git(&config, &main, &["commit", "-q", "-a", "-m", "second"]);
        let second = git(&config, &main, &["rev-parse", "HEAD"]);
        let worktree = root.join("review-2");
        git(
            &config,
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "review-2",
                worktree.to_str().unwrap(),
                &first,
            ],
        );
        let repo = Self {
            _temp: temp,
            config,
            worktree,
            first,
            second,
        };
        repo.record(&repo.first);
        repo
    }

    fn git(&self, args: &[&str]) -> String {
        git(&self.config, &self.worktree, args)
    }

    fn record_file(&self) -> PathBuf {
        let git_dir = PathBuf::from(self.git(&["rev-parse", "--absolute-git-dir"]));
        git_dir.join(REVIEW_HEAD_FILE)
    }

    fn record(&self, oid: &str) {
        fs::write(self.record_file(), format!("{oid}\n")).unwrap();
    }

    fn recorded(&self) -> String {
        fs::read_to_string(self.record_file())
            .unwrap()
            .trim()
            .to_string()
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    fn make_dirty(&self) {
        fs::write(self.worktree.join("a.txt"), "edited\n").unwrap();
    }
}

fn todo(name: &str) -> Todo {
    Todo {
        id: None,
        name: name.to_string(),
        role: None,
        workflow: None,
        state: TodoState::Open,
        started: None,
        extra: Default::default(),
    }
}

fn leaf_task(dir: PathBuf, file: TaskFile) -> Task {
    Task {
        slug: "review-2".to_string(),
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
        children: Vec::new(),
    }
}

fn group_task(dir: PathBuf, child: Task) -> Task {
    let mut file = TaskFile::new("App", Kind::Other);
    file.id = "group".to_string();
    Task {
        slug: "app".to_string(),
        children: vec![child],
        ..leaf_task(dir, file)
    }
}

fn find<'a>(task: &'a mut Task, dir: &Path) -> Option<&'a mut Task> {
    if task.dir == dir {
        return Some(task);
    }
    task.children.iter_mut().find_map(|child| find(child, dir))
}

/// Task writes kept in memory.
pub(crate) struct MemoryWrites {
    tree: Mutex<WorkTree>,
}

impl MemoryWrites {
    /// Sets the state of the todo `name` of the review leaf.
    pub(crate) fn set_todo(&self, name: &str, state: TodoState) {
        let mut tree = self.tree.lock().unwrap();
        let dir = tree.task_by_id(TASK).unwrap().dir.clone();
        let task = find(&mut tree.projects[0].task, &dir).unwrap();
        for todo in &mut task.file.as_mut().unwrap().todos {
            if todo.name == name {
                todo.state = state;
            }
        }
    }

    pub(crate) fn todos(&self) -> Vec<(String, TodoState)> {
        let tree = self.tree.lock().unwrap();
        tree.task_by_id(TASK)
            .unwrap()
            .file
            .as_ref()
            .unwrap()
            .todos
            .iter()
            .map(|todo| (todo.name.clone(), todo.state))
            .collect()
    }
}

impl TaskWrites for MemoryWrites {
    fn tree(&self, _: &gpui::App) -> Option<Arc<WorkTree>> {
        Some(Arc::new(self.tree.lock().unwrap().clone()))
    }

    fn write(
        &self,
        ctx: WorkContext,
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
                    find(&mut tree.projects[0].task, dir).unwrap().file = Some(file.clone());
                }
                other => panic!("unexpected write {other:?}"),
            }
        }
        gpui::Task::ready(Ok(change))
    }

    fn merge_is_ship(&self, _: &Task, _: &gpui::App) -> bool {
        false
    }
}

/// Run worktrees that are plain directories; a test can make them fail.
struct DirWorktrees {
    root: PathBuf,
    error: Arc<Mutex<Option<WorktreeError>>>,
}

impl RunWorktrees for DirWorktrees {
    fn create(
        &mut self,
        task: &TaskCheckout,
        run_id: &str,
        attempt: u32,
        _: &WorkflowsSettings,
    ) -> Result<RunWorktree, WorktreeError> {
        if let Some(error) = self.error.lock().unwrap().clone() {
            return Err(error);
        }
        let run_dir = self.root.join(format!("{}-{run_id}-{attempt}", task.slug));
        let path = run_dir.join("run");
        fs::create_dir_all(&path).unwrap();
        Ok(RunWorktree {
            git_dir: run_dir.join("git"),
            run_dir,
            path,
            branch: format!("review-2-run-{attempt}"),
        })
    }
}

pub(crate) struct World {
    pub(crate) repo: Repo,
    pub(crate) writes: Arc<MemoryWrites>,
    pub(crate) engine: WorkflowEngine,
    worktree_error: Arc<Mutex<Option<WorktreeError>>>,
    _definitions: TempDir,
}

fn write_definition(profile: &Path, name: &str) {
    let dir = profile.join(name.replace(' ', "-").to_lowercase());
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(DEFINITION_FILE), DEFINITION.replace("NAME", name)).unwrap();
    fs::write(dir.join("work.md"), "Do the work\n").unwrap();
}

/// A review leaf with its worktree (when `with_worktree`) and an engine over the scripted runner
/// whose definitions are the three review workflows.
pub(crate) fn world(with_worktree: bool, cx: &mut TestAppContext) -> World {
    let repo = Repo::new();
    let definitions = TempDir::new().unwrap();
    let root = definitions.path().canonicalize().unwrap();
    let profile = root.join("workflows");
    for name in CONFIGURED.into_iter().chain([DIAGRAM_WORKFLOW]) {
        write_definition(&profile, name);
    }
    let mut file = TaskFile::new("Review #2", Kind::Review);
    file.id = TASK.to_string();
    file.branch = Some("review-2".to_string());
    if with_worktree {
        file.worktree = Some(repo.worktree.to_string_lossy().into_owned());
    }
    file.todos = vec![todo("prepare"), todo("review")];
    let project_dir = root.join("work").join("app");
    let leaf = leaf_task(project_dir.join("tasks").join("review-2"), file);
    let tree = WorkTree {
        root: root.join("work"),
        projects: vec![Project {
            slug: "app".to_string(),
            file: None,
            task: group_task(project_dir, leaf),
        }],
        ..WorkTree::default()
    };
    cx.update(|cx| {
        if !cx.has_global::<SettingsStore>() {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            WorkflowsSettings::register(cx);
        }
    });
    let worktree_error: Arc<Mutex<Option<WorktreeError>>> = Arc::default();
    let settings = WorkflowsSettings {
        enabled: true,
        min_free_disk_mb: 0,
        ..WorkflowsSettings::default()
    };
    let lifecycle = Lifecycle::new(
        Box::new(FakeRunner::new()) as EngineRunner,
        Box::new(DirWorktrees {
            root: root.join("runs"),
            error: worktree_error.clone(),
        }),
        settings,
    );
    let writes = Arc::new(MemoryWrites {
        tree: Mutex::new(tree),
    });
    let dirs = LayerDirs {
        profile: Some(profile),
        ..LayerDirs::default()
    };
    let engine = WorkflowEngine::with_lifecycle(dirs, lifecycle).with_task_writes(writes.clone());
    World {
        repo,
        writes,
        engine,
        worktree_error,
        _definitions: definitions,
    }
}

fn data(head: &str) -> Arc<PrData> {
    Arc::new(PrData {
        pr: pull_request(head, "main"),
        threads: Vec::new(),
        stack: Vec::new(),
        files: Vec::new(),
        fetched_at: SystemTime::UNIX_EPOCH,
    })
}

fn dialog(world: &World, cx: &mut VisualTestContext) -> Entity<StartDialog> {
    dialog_for(
        world,
        CONFIGURED.iter().map(|name| name.to_string()).collect(),
        cx,
    )
}

/// The dialog of a review whose `review.workflows` is `configured`.
fn dialog_for(
    world: &World,
    configured: Vec<String>,
    cx: &mut VisualTestContext,
) -> Entity<StartDialog> {
    let input = StartInput {
        task_id: TASK.to_string(),
        data: Some(data(&world.repo.second)),
        configured,
        engine: Some(world.engine.clone()),
        writes: world.writes.clone(),
    };
    cx.new(|cx| StartDialog::new(input, cx))
}

async fn press(dialog: &Entity<StartDialog>, key: &str, cx: &mut VisualTestContext) -> bool {
    dialog.update(cx, |dialog, cx| dialog.press_digit(key, cx))
}

async fn start(dialog: &Entity<StartDialog>, cx: &mut VisualTestContext) -> Option<Started> {
    let task = cx.update(|window, cx| dialog.update(cx, |dialog, cx| dialog.start(window, cx)));
    task.await
}

async fn check(dialog: &Entity<StartDialog>, cx: &mut VisualTestContext) {
    let task = dialog.update(cx, |dialog, cx| dialog.check(cx));
    task.await;
}

fn active_workflow(world: &World, cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, _| world.engine.active_run(TASK).map(|run| run.workflow))
}

#[test]
fn rows_keep_the_workflows_that_exist_in_order_then_none() {
    let configured: Vec<String> = ["a", "ghost", "b", "a"].map(String::from).to_vec();

    let found = rows(&configured, |name| name != "ghost");

    assert_eq!(
        found,
        vec![
            Row::Workflow("a".into()),
            Row::Workflow("b".into()),
            Row::None
        ]
    );
    assert_eq!(found[2].label(), NONE_LABEL);
}

#[gpui::test]
async fn the_dialog_lists_the_three_review_workflows_and_none(cx: &mut TestAppContext) {
    let world = world(true, cx);
    let cx = cx.add_empty_window();

    let dialog = dialog(&world, cx);

    dialog.read_with(cx, |dialog, _| {
        let labels: Vec<&str> = dialog.rows().iter().map(Row::label).collect();
        assert_eq!(
            labels,
            [
                "explain PR",
                "PR risk findings",
                "full PR review",
                NONE_LABEL
            ]
        );
        assert_eq!(dialog.selected(), 0);
    });
}

/// The names `review.workflows` has in the settings of `cx`.
fn configured_workflows(cx: &mut VisualTestContext) -> Vec<String> {
    cx.update(|_, cx| ReviewSettings::get_global(cx).workflows.clone())
}

#[gpui::test]
async fn by_default_review_workflows_are_the_three_and_the_dialog_has_no_diagram_row(
    cx: &mut TestAppContext,
) {
    let world = world(true, cx);
    let cx = cx.add_empty_window();

    let configured = configured_workflows(cx);
    let dialog = dialog_for(&world, configured.clone(), cx);

    assert_eq!(configured, CONFIGURED);
    dialog.read_with(cx, |dialog, _| {
        let labels: Vec<&str> = dialog.rows().iter().map(Row::label).collect();
        assert_eq!(
            labels,
            [
                "explain PR",
                "PR risk findings",
                "full PR review",
                NONE_LABEL
            ]
        );
        assert!(!labels.contains(&DIAGRAM_WORKFLOW));
    });
    assert!(!press(&dialog, "5", cx).await, "there is no fifth row");
}

#[gpui::test]
async fn a_configured_diagram_workflow_is_row_four_and_none_moves_to_row_five(
    cx: &mut TestAppContext,
) {
    let world = world(true, cx);
    let cx = cx.add_empty_window();
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let review = content.review.get_or_insert_default();
                let mut names: Vec<String> = CONFIGURED.iter().map(|n| n.to_string()).collect();
                names.push(DIAGRAM_WORKFLOW.to_string());
                review.workflows = Some(names);
            });
        });
    });

    let dialog = dialog_for(&world, configured_workflows(cx), cx);

    dialog.read_with(cx, |dialog, _| {
        let labels: Vec<&str> = dialog.rows().iter().map(Row::label).collect();
        assert_eq!(
            labels,
            [
                "explain PR",
                "PR risk findings",
                "full PR review",
                DIAGRAM_WORKFLOW,
                NONE_LABEL
            ]
        );
    });
    assert!(press(&dialog, "4", cx).await);
    assert_eq!(
        dialog.read_with(cx, |dialog, _| dialog.selected_row().clone()),
        Row::Workflow(DIAGRAM_WORKFLOW.to_string())
    );
    assert!(press(&dialog, "5", cx).await);
    assert_eq!(
        dialog.read_with(cx, |dialog, _| dialog.selected_row().clone()),
        Row::None
    );
    assert!(!press(&dialog, "6", cx).await);
}

#[gpui::test]
async fn none_skips_prepare_and_starts_no_run(cx: &mut TestAppContext) {
    let world = world(true, cx);
    let cx = cx.add_empty_window();
    let dialog = dialog(&world, cx);

    assert!(press(&dialog, "4", cx).await);
    let started = start(&dialog, cx).await;

    assert_eq!(started, Some(Started::Skipped));
    assert_eq!(
        world.writes.todos(),
        vec![
            ("prepare".to_string(), TodoState::Skipped),
            ("review".to_string(), TodoState::Open)
        ]
    );
    assert_eq!(active_workflow(&world, cx), None);
    assert_eq!(world.repo.head(), world.repo.first, "no worktree moves");
}

#[gpui::test]
async fn keys_one_to_four_pick_a_row_and_the_selected_workflow_starts(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = world(true, cx);
    let cx = cx.add_empty_window();
    let dialog = dialog(&world, cx);

    assert!(press(&dialog, "2", cx).await);
    assert_eq!(dialog.read_with(cx, |dialog, _| dialog.selected()), 1);
    assert!(press(&dialog, "3", cx).await);
    assert_eq!(dialog.read_with(cx, |dialog, _| dialog.selected()), 2);
    assert!(press(&dialog, "1", cx).await);
    assert!(!press(&dialog, "5", cx).await, "there is no fifth row");
    assert!(!press(&dialog, "x", cx).await);
    assert_eq!(dialog.read_with(cx, |dialog, _| dialog.selected()), 0);
    assert!(press(&dialog, "2", cx).await);

    let started = start(&dialog, cx).await;

    assert!(matches!(started, Some(Started::Workflow { .. })));
    assert_eq!(
        active_workflow(&world, cx).as_deref(),
        Some("PR risk findings")
    );
    assert_eq!(
        world.writes.todos()[0].1,
        TodoState::Open,
        "the workflow takes the todo; the dialog skips nothing"
    );
}

#[gpui::test]
async fn a_dirty_worktree_is_not_moved_and_the_dialog_says_so(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = world(true, cx);
    world.repo.make_dirty();
    let cx = cx.add_empty_window();
    let dialog = dialog(&world, cx);

    check(&dialog, cx).await;

    let note = dialog.read_with(cx, |dialog, _| dialog.note().map(str::to_string));
    assert!(note.unwrap().contains("uncommitted changes"));
    let started = start(&dialog, cx).await;
    let Some(Started::Workflow { worktree, .. }) = started else {
        panic!("the workflow still starts on the worktree as it is");
    };
    assert!(matches!(worktree, WorktreeMove::Stays(reason) if reason.contains("uncommitted")));
    assert_eq!(world.repo.head(), world.repo.first);
    assert_eq!(world.repo.recorded(), world.repo.first);
    assert_eq!(
        fs::read_to_string(world.repo.worktree.join("a.txt")).unwrap(),
        "edited\n"
    );
}

#[gpui::test]
async fn a_clean_worktree_at_the_recorded_head_is_moved_and_recorded(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = world(true, cx);
    let cx = cx.add_empty_window();
    let dialog = dialog(&world, cx);

    check(&dialog, cx).await;
    let note = dialog.read_with(cx, |dialog, _| dialog.note().map(str::to_string));
    assert!(note.unwrap().contains("moves to the current head"));
    let started = start(&dialog, cx).await;

    assert!(matches!(
        started,
        Some(Started::Workflow {
            worktree: WorktreeMove::Moved { .. },
            ..
        })
    ));
    assert_eq!(world.repo.head(), world.repo.second);
    assert_eq!(world.repo.recorded(), world.repo.second);
    assert_eq!(
        fs::read_to_string(world.repo.worktree.join("a.txt")).unwrap(),
        "two\n"
    );
}

#[gpui::test]
async fn an_active_run_refuses_and_nothing_moves(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = world(true, cx);
    let cx = cx.add_empty_window();
    cx.update(|_, cx| {
        let request = StartRequest {
            workflow: Some("explain PR".to_string()),
            ..StartRequest::new(TASK)
        };
        world.engine.start(request, cx).unwrap();
    });
    cx.run_until_parked();
    let dialog = dialog(&world, cx);

    let started = start(&dialog, cx).await;

    assert_eq!(started, None);
    let error = dialog.read_with(cx, |dialog, _| dialog.error().map(str::to_string));
    assert!(error.unwrap().contains("Run in progress"));
    assert_eq!(
        world.repo.head(),
        world.repo.first,
        "a refusal moves nothing"
    );
    assert_eq!(world.repo.recorded(), world.repo.first);
}

#[gpui::test]
async fn with_no_worktree_workflows_are_refused_with_the_reason_and_none_works(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let world = world(false, cx);
    let cx = cx.add_empty_window();
    let dialog = dialog(&world, cx);
    let note = dialog.read_with(cx, |dialog, _| dialog.note().map(str::to_string));
    assert!(note.unwrap().contains("no worktree yet"));

    assert_eq!(start(&dialog, cx).await, None);
    let error = dialog.read_with(cx, |dialog, _| dialog.error().map(str::to_string));
    assert!(error.unwrap().contains("no worktree yet"));
    assert_eq!(active_workflow(&world, cx), None);

    assert!(press(&dialog, "4", cx).await);
    assert_eq!(start(&dialog, cx).await, Some(Started::Skipped));
    assert_eq!(world.writes.todos()[0].1, TodoState::Skipped);
}

#[gpui::test]
async fn a_start_the_engine_refuses_shows_its_refusal_and_puts_the_worktree_back(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let world = world(true, cx);
    *world.worktree_error.lock().unwrap() = Some(WorktreeError::Io {
        path: PathBuf::from("/runs"),
        message: "disk went away".to_string(),
    });
    let cx = cx.add_empty_window();
    let dialog = dialog(&world, cx);

    let started = start(&dialog, cx).await;

    assert_eq!(started, None);
    let error = dialog.read_with(cx, |dialog, _| dialog.error().map(str::to_string));
    assert!(error.unwrap().contains("disk went away"));
    assert_eq!(world.repo.head(), world.repo.first);
    assert_eq!(world.repo.recorded(), world.repo.first);

    *world.worktree_error.lock().unwrap() = None;
    let retried = start(&dialog, cx).await;
    assert!(matches!(retried, Some(Started::Workflow { .. })));
    assert_eq!(world.repo.head(), world.repo.second);
}

#[gpui::test]
async fn a_crash_between_the_move_and_the_start_leaves_a_recorded_head_and_a_retry_starts(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let world = world(true, cx);

    // The process died right after the move: the worktree is at the new head, and so is the record.
    assert_eq!(
        move_worktree(&world.repo.worktree, &world.repo.second),
        WorktreeMove::Moved {
            from: world.repo.first.clone()
        }
    );
    assert_eq!(world.repo.head(), world.repo.second);
    assert_eq!(world.repo.recorded(), world.repo.second);

    let cx = cx.add_empty_window();
    let dialog = dialog(&world, cx);
    let started = start(&dialog, cx).await;

    assert!(matches!(
        started,
        Some(Started::Workflow {
            worktree: WorktreeMove::Current,
            ..
        })
    ));
    assert_eq!(active_workflow(&world, cx).as_deref(), Some("explain PR"));
}

#[test]
fn a_worktree_with_commits_the_review_did_not_make_is_never_moved() {
    let repo = Repo::new();
    fs::write(repo.worktree.join("b.txt"), "mine\n").unwrap();
    repo.git(&["add", "b.txt"]);
    repo.git(&["commit", "-q", "-m", "local work"]);
    let local = repo.head();

    let found = check_worktree(&repo.worktree, &repo.second);

    assert!(matches!(&found, WorktreeCheck::Stays(reason) if reason.contains("not at")));
    assert!(matches!(
        move_worktree(&repo.worktree, &repo.second),
        WorktreeMove::Stays(_)
    ));
    assert_eq!(repo.head(), local);
    assert_eq!(repo.recorded(), repo.first);
}

#[test]
fn a_worktree_with_no_record_is_never_moved() {
    let repo = Repo::new();
    fs::remove_file(repo.record_file()).unwrap();

    assert!(matches!(
        move_worktree(&repo.worktree, &repo.second),
        WorktreeMove::Stays(reason) if reason.contains("no record")
    ));
    assert_eq!(repo.head(), repo.first);
}

#[test]
fn uncommitted_changes_stop_the_move_but_a_current_worktree_needs_none() {
    let repo = Repo::new();
    repo.make_dirty();
    assert!(matches!(
        check_worktree(&repo.worktree, &repo.second),
        WorktreeCheck::Stays(reason) if reason.contains("uncommitted")
    ));
    assert_eq!(
        check_worktree(&repo.worktree, &repo.first),
        WorktreeCheck::Stays("it has uncommitted changes".into())
    );

    repo.git(&["checkout", "--", "a.txt"]);
    assert_eq!(
        check_worktree(&repo.worktree, &repo.first),
        WorktreeCheck::Current
    );
    assert_eq!(
        check_worktree(&repo.worktree, &repo.second),
        WorktreeCheck::Moves {
            from: repo.first.clone()
        }
    );
}

#[test]
fn a_crash_after_the_reset_before_the_record_is_caught_up_by_the_next_check() {
    let repo = Repo::new();
    repo.git(&["reset", "-q", "--keep", &repo.second]);
    assert_eq!(repo.recorded(), repo.first);

    assert_eq!(
        check_worktree(&repo.worktree, &repo.second),
        WorktreeCheck::Current
    );
    assert_eq!(repo.recorded(), repo.second);
}

#[test]
fn moving_back_leaves_a_worktree_that_left_the_head_or_has_changes() {
    let repo = Repo::new();
    assert!(matches!(
        move_worktree(&repo.worktree, &repo.second),
        WorktreeMove::Moved { .. }
    ));
    repo.make_dirty();
    move_back(&repo.worktree, &repo.first, &repo.second).unwrap();
    assert_eq!(repo.head(), repo.second);

    repo.git(&["checkout", "--", "a.txt"]);
    move_back(&repo.worktree, &repo.first, &repo.second).unwrap();
    assert_eq!(repo.head(), repo.first);
    assert_eq!(repo.recorded(), repo.first);
}
