//! Work started with no window: the engine `init` alone, a project made through the engine and
//! loaded by the store, and a task started with `start_task_headless`. Real git in a temporary
//! directory, as the worktree tests use.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use bongos_work_model::commands::default_todos;
use bongos_work_model::fixtures::ctx;
use bongos_work_model::store::load;
use bongos_work_model::{Kind, TaskFile, layout, serialize_task};
use fs::RealFs;
use futures::channel::mpsc;
use futures::{FutureExt as _, StreamExt as _};
use gpui::{AppContext as _, TestAppContext, UpdateGlobal as _};
use settings::{SettingsStore, WorkRepositoryContent};
use tempfile::TempDir;

use crate::projects_engine::create_old_format_project;
use crate::worktrees_engine::start_task_headless;
use crate::{WorkDirs, WorkStore};

/// Runs git in `dir` with no user or system configuration, and returns its trimmed output.
// Blocking is fine here: the fixtures are made before, or between, the steps of the test.
#[allow(clippy::disallowed_methods)]
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// Turns work on (project repositories off, so no record is opened) and lists the repository
/// `invoicing` at `path`.
fn configure(cx: &mut TestAppContext, path: &Path) {
    configure_with_setup(cx, path, None);
}

/// [`configure`] with the repository's setup command `setup_command`.
fn configure_with_setup(cx: &mut TestAppContext, path: &Path, setup_command: Option<String>) {
    let path = path.to_string_lossy().into_owned();
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                let work = content.work.get_or_insert_default();
                work.enabled = Some(true);
                work.repositories = Some(vec![WorkRepositoryContent {
                    name: "invoicing".to_string(),
                    path,
                    setup_command,
                    merge_is_ship: None,
                    deployments: None,
                    branch_template: None,
                    worktree_root: None,
                }]);
                content.project_repository.get_or_insert_default().enabled = Some(false);
            });
        });
    });
}

/// Whether the store's snapshot holds the leaf `l1`.
fn holds_leaf(store: &WorkStore) -> bool {
    store
        .snapshot()
        .is_some_and(|tree| tree.task_by_id("l1").is_some())
}

/// The global store once it published a tree holding the leaf `l1`.
async fn loaded_store(cx: &mut TestAppContext) -> gpui::Entity<WorkStore> {
    let store = cx
        .update(|cx| WorkStore::global(cx))
        .expect("init sets the global store");
    // RealFs loads on real threads, so wait for the store to publish a tree holding the leaf; the
    // long timer only keeps a broken load from hanging the test.
    let (loaded_tx, mut loaded_rx) = mpsc::unbounded::<()>();
    let _subscription = cx.update(|cx| {
        cx.observe(&store, move |store, cx| {
            if holds_leaf(store.read(cx)) {
                loaded_tx.unbounded_send(()).ok();
            }
        })
    });
    if !store.read_with(cx, |store, _| holds_leaf(store)) {
        let mut hang_guard = cx.executor().timer(Duration::from_secs(120)).fuse();
        futures::select_biased! {
            _ = loaded_rx.next() => {}
            _ = hang_guard => panic!("the store did not load the tree in 120 s"),
        }
    }
    store
}

/// A project `Invoicing` under `root` with one pr-ship leaf `l1` (`backfill`) to start.
fn project_with_leaf(root: &Path) {
    let project =
        create_old_format_project(root, "Invoicing", vec!["invoicing".to_string()]).unwrap();
    let mut leaf = TaskFile::new("Backfill", Kind::PrShip);
    leaf.id = "l1".to_string();
    leaf.todos = default_todos(Kind::PrShip);
    let leaf_dir = layout::child_dir(&project, "backfill");
    std::fs::create_dir_all(&leaf_dir).unwrap();
    std::fs::write(layout::task_file(&leaf_dir), serialize_task(&leaf).unwrap()).unwrap();
}

/// An entity to hold the context a window-free start runs in.
struct Probe;

#[gpui::test]
async fn the_engine_alone_loads_a_project_and_starts_a_task_with_no_window(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let temp = TempDir::new().unwrap();
    let base = std::fs::canonicalize(temp.path()).unwrap();
    let root = base.join("work");
    let real = base.join("invoicing");
    std::fs::create_dir_all(&real).unwrap();
    git(&real, &["init", "-q", "-b", "main"]);
    git(&real, &["commit", "-q", "--allow-empty", "-m", "first"]);
    let main = git(&real, &["rev-parse", "main"]);

    // The project, made the way setup makes it, with one leaf to start.
    let project =
        create_old_format_project(&root, "Invoicing", vec!["invoicing".to_string()]).unwrap();
    let mut leaf = TaskFile::new("Backfill", Kind::PrShip);
    leaf.id = "l1".to_string();
    leaf.todos = default_todos(Kind::PrShip);
    let leaf_dir = layout::child_dir(&project, "backfill");
    std::fs::create_dir_all(&leaf_dir).unwrap();
    std::fs::write(layout::task_file(&leaf_dir), serialize_task(&leaf).unwrap()).unwrap();

    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
    });
    configure(cx, &real);
    let fs = Arc::new(RealFs::new(None, cx.executor()));
    let dirs = WorkDirs::for_test(root.clone());
    cx.update(|cx| crate::init(fs, dirs, cx));
    assert_eq!(cx.windows().len(), 0, "the engine opens no window");

    let store = loaded_store(cx).await;
    let tree = store
        .read_with(cx, |store, _| store.snapshot())
        .expect("the store loads the tree");
    assert!(
        tree.projects.iter().any(|open| open
            .file
            .as_ref()
            .is_some_and(|file| file.title == "Invoicing")),
        "the project is open in the store"
    );
    assert!(tree.task_by_id("l1").is_some(), "the leaf is loaded");

    let probe = cx.new(|_| Probe);
    let record = probe
        .update(cx, |_, cx| start_task_headless("l1", ctx(), cx))
        .await
        .unwrap();

    let worktree: PathBuf = root
        .with_file_name("central-worktrees")
        .join("invoicing")
        .join("backfill");
    assert_eq!(record.started.branch, "backfill");
    assert_eq!(record.started.base_sha.as_deref(), Some(main.as_str()));
    assert_eq!(record.started.worktree, worktree.to_string_lossy());
    assert_eq!(git(&worktree, &["branch", "--show-current"]), "backfill");
    let file = load(&root)
        .task_by_id("l1")
        .and_then(|task| task.file.clone())
        .expect("the leaf is on disk");
    assert_eq!(file.worktree.as_deref(), Some(&*worktree.to_string_lossy()));
    assert!(file.todos[0].started.is_some());
}

#[gpui::test]
async fn under_a_runner_label_the_setup_command_runs_once(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let temp = TempDir::new().unwrap();
    let base = std::fs::canonicalize(temp.path()).unwrap();
    let root = base.join("work");
    let real = base.join("invoicing");
    std::fs::create_dir_all(&real).unwrap();
    git(&real, &["init", "-q", "-b", "main"]);
    git(&real, &["commit", "-q", "--allow-empty", "-m", "first"]);
    project_with_leaf(&root);
    let ran = base.join("setup-ran");
    let setup = format!("pwd >> '{}'", ran.display());

    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
    });
    configure_with_setup(cx, &real, Some(setup));
    let fs = Arc::new(RealFs::new(None, cx.executor()));
    cx.update(|cx| crate::init(fs, WorkDirs::for_test(root.clone()), cx));
    cx.update(|cx| {
        crate::repositories_engine::RepositorySource::set_runner_label(
            Some("linux".to_string()),
            cx,
        )
    });
    loaded_store(cx).await;

    let probe = cx.new(|_| Probe);
    let record = probe
        .update(cx, |_, cx| start_task_headless("l1", ctx(), cx))
        .await
        .unwrap();
    assert!(record.skipped.is_empty(), "{:?}", record.skipped);
    assert_eq!(record.after_start, None);
    let worktree = std::fs::canonicalize(&record.started.worktree).unwrap();
    assert_eq!(
        std::fs::read_to_string(&ran).unwrap(),
        format!("{}\n", worktree.display()),
        "the setup command ran once, in the new worktree"
    );

    // A second start of the same task (refused, or finding the worktree again) runs nothing.
    let _ = probe
        .update(cx, |_, cx| start_task_headless("l1", ctx(), cx))
        .await;
    assert_eq!(std::fs::read_to_string(&ran).unwrap().lines().count(), 1);
}
