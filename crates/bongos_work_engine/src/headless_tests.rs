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
    let path = path.to_string_lossy().into_owned();
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                let work = content.work.get_or_insert_default();
                work.enabled = Some(true);
                work.repositories = Some(vec![WorkRepositoryContent {
                    name: "invoicing".to_string(),
                    path,
                    setup_command: None,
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
