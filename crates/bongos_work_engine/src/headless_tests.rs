//! Work started with no window: the engine `init` alone, a project made through the engine and
//! loaded by the store, and a task started with `start_task_headless`. Real git in a temporary
//! directory, as the worktree tests use.

use std::path::{Path, PathBuf};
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

use bongos_workflow_model::{FailureClass, FailureReason};

use crate::branch_sync::SyncTarget;
use crate::projects_engine::create_old_format_project;
use crate::repositories_engine::RepositorySource;
use crate::worktrees_engine::{
    Layout, Plan, Recorded, StartRefused, plan, start_planned, start_task_headless,
};
use crate::{WorkDirs, WorkStore};

/// Runs git in `dir` with no user or system configuration, and returns its trimmed output.
fn git(dir: &Path, args: &[&str]) -> String {
    bongos_test_support::git::Isolation::new().git_in(dir, args)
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
    store_until(cx, &store, "load the tree", holds_leaf).await;
    store
}

/// Waits until `store` holds what `holds` looks for.
async fn store_until(
    cx: &mut TestAppContext,
    store: &gpui::Entity<WorkStore>,
    what: &str,
    holds: fn(&WorkStore) -> bool,
) {
    // RealFs loads on real threads, so wait for the store to publish a tree that holds it; the
    // long timer only keeps a broken load from hanging the test.
    let (loaded_tx, mut loaded_rx) = mpsc::unbounded::<()>();
    let _subscription = cx.update(|cx| {
        cx.observe(store, move |store, cx| {
            if holds(store.read(cx)) {
                loaded_tx.unbounded_send(()).ok();
            }
        })
    });
    if !store.read_with(cx, |store, _| holds(store)) {
        let mut hang_guard = cx.executor().timer(Duration::from_secs(120)).fuse();
        futures::select_biased! {
            _ = loaded_rx.next() => {}
            _ = hang_guard => panic!("the store did not {what} in 120 s"),
        }
    }
}

/// A project `Invoicing` under `root` with one pr-ship leaf `l1` (`backfill`) to start; the
/// leaf's file and what it holds.
fn project_with_leaf(root: &Path) -> (PathBuf, TaskFile) {
    let project =
        create_old_format_project(root, "Invoicing", vec!["invoicing".to_string()]).unwrap();
    let mut leaf = TaskFile::new("Backfill", Kind::PrShip);
    leaf.id = "l1".to_string();
    leaf.todos = default_todos(Kind::PrShip);
    let leaf_dir = layout::child_dir(&project, "backfill");
    std::fs::create_dir_all(&leaf_dir).unwrap();
    let file = layout::task_file(&leaf_dir);
    std::fs::write(&file, serialize_task(&leaf).unwrap()).unwrap();
    (file, leaf)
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
        .update(cx, |_, cx| start_task_headless("l1", None, ctx(), cx))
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
    let (leaf_file, leaf) = project_with_leaf(&root);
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
    let store = loaded_store(cx).await;

    let probe = cx.new(|_| Probe);
    let record = probe
        .update(cx, |_, cx| start_task_headless("l1", None, ctx(), cx))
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

    // The start is forgotten, as when an earlier start made the worktree but was not recorded:
    // the second start finds the worktree again and reaches the setup, which the marker skips.
    std::fs::write(&leaf_file, serialize_task(&leaf).unwrap()).unwrap();
    store_until(cx, &store, "forget the worktree", |store| {
        store.snapshot().is_some_and(|tree| {
            tree.task_by_id("l1")
                .and_then(|task| task.file.as_ref())
                .is_some_and(|file| file.worktree.is_none())
        })
    })
    .await;
    let again = probe
        .update(cx, |_, cx| start_task_headless("l1", None, ctx(), cx))
        .await
        .unwrap();
    assert_eq!(again.started.worktree, record.started.worktree);
    assert!(again.skipped.is_empty(), "{:?}", again.skipped);
    assert_eq!(again.after_start, None);
    assert_eq!(std::fs::read_to_string(&ran).unwrap().lines().count(), 1);
}

/// A checkout of `invoicing` at `base/invoicing` whose `origin` is a bare repository beside it,
/// with `main` pushed; `main`'s commit.
fn checkout_with_remote(base: &Path) -> (PathBuf, String) {
    let real = base.join("invoicing");
    git(base, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
    std::fs::create_dir_all(&real).unwrap();
    git(&real, &["init", "-q", "-b", "main"]);
    git(&real, &["commit", "-q", "--allow-empty", "-m", "first"]);
    let url = format!("file://{}", base.join("remote.git").display());
    git(&real, &["remote", "add", "origin", &url]);
    git(&real, &["push", "-q", "origin", "main"]);
    let main = git(&real, &["rev-parse", "main"]);
    (real, main)
}

/// Plans the start of `l1` as `start_task_headless` does, synced with `real`'s `origin`, and runs
/// it through `start_planned`; why it was refused.
async fn synced_start_refusal(cx: &mut TestAppContext, real: &Path) -> StartRefused {
    synced_start(cx, real, None)
        .await
        .err()
        .expect("the start is refused")
}

/// Plans the start of `l1` as `start_task_headless` does, synced with `real`'s `origin` and, with
/// `group`, as a leaf of the group whose branch that is, and runs it through `start_planned`.
async fn synced_start(
    cx: &mut TestAppContext,
    real: &Path,
    group: Option<&str>,
) -> Result<Recorded, StartRefused> {
    synced_start_ensuring(cx, real, group, false).await
}

/// [`synced_start`], with the group branch made on the remote first when `ensure` is set, as a
/// start on a runner does.
async fn synced_start_ensuring(
    cx: &mut TestAppContext,
    real: &Path,
    group: Option<&str>,
    ensure: bool,
) -> Result<Recorded, StartRefused> {
    let request = cx.update(|cx| {
        let tree = WorkStore::global(cx).unwrap().read(cx).snapshot().unwrap();
        let layout = Layout {
            default_root: None,
            home: util::paths::home_dir().clone(),
            central: crate::central_worktrees_dir(cx).unwrap(),
        };
        let repositories = RepositorySource::all(cx);
        match plan(&tree, "l1", &repositories, &layout) {
            Ok(Plan::Ready(request)) => request,
            _ => panic!("expected a ready plan"),
        }
    });
    let target = SyncTarget::new("invoicing", real)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    let probe = cx.new(|_| Probe);
    let request = request
        .with_sync(target)
        .with_group_branch(group.map(str::to_string))
        .ensuring_group_branch(ensure);
    probe
        .update(cx, |_, cx| start_planned(request, None, ctx(), cx))
        .await
}

/// The engine on a project with the leaf `l1` in the repository at `real`, its store loaded.
async fn engine_on(cx: &mut TestAppContext, root: &Path, real: &Path) {
    project_with_leaf(root);
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
    });
    configure(cx, real);
    let fs = Arc::new(RealFs::new(None, cx.executor()));
    cx.update(|cx| crate::init(fs, WorkDirs::for_test(root.to_path_buf()), cx));
    loaded_store(cx).await;
}

fn recorded_worktree(root: &Path) -> Option<String> {
    load(root)
        .task_by_id("l1")
        .and_then(|task| task.file.clone())
        .expect("the leaf is on disk")
        .worktree
}

#[gpui::test]
async fn a_start_on_diverged_branches_tells_the_caller_push_rejected_with_both_tips(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let temp = TempDir::new().unwrap();
    let base = std::fs::canonicalize(temp.path()).unwrap();
    let root = base.join("work");
    let (real, main) = checkout_with_remote(&base);
    let tree = git(&real, &["rev-parse", "main^{tree}"]);
    let mine = git(&real, &["commit-tree", &tree, "-p", &main, "-m", "mine"]);
    let theirs = git(&real, &["commit-tree", &tree, "-p", &main, "-m", "theirs"]);
    git(&real, &["update-ref", "refs/heads/backfill", &mine]);
    git(
        &real,
        &[
            "push",
            "-q",
            "origin",
            &format!("{theirs}:refs/heads/backfill"),
        ],
    );
    engine_on(cx, &root, &real).await;

    let refused = synced_start_refusal(cx, &real).await;

    assert_eq!(refused.reason, Some(FailureReason::PushRejected));
    assert!(refused.message.contains(&mine), "{refused}");
    assert!(refused.message.contains(&theirs), "{refused}");
    assert_eq!(git(&real, &["rev-parse", "refs/heads/backfill"]), mine);
    assert_eq!(recorded_worktree(&root), None, "nothing is recorded");
}

#[gpui::test]
async fn a_start_whose_fetch_fails_tells_the_caller_an_environment_reason(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let temp = TempDir::new().unwrap();
    let base = std::fs::canonicalize(temp.path()).unwrap();
    let root = base.join("work");
    let (real, _) = checkout_with_remote(&base);
    let missing = format!("file://{}", base.join("missing.git").display());
    git(&real, &["remote", "set-url", "origin", &missing]);
    engine_on(cx, &root, &real).await;

    let refused = synced_start_refusal(cx, &real).await;

    assert_eq!(refused.reason, Some(FailureReason::RepositoryUnavailable));
    assert_eq!(
        refused.reason.map(FailureReason::class),
        Some(FailureClass::Environment)
    );
    assert_eq!(git(&real, &["branch", "--list", "backfill"]), "");
    assert_eq!(recorded_worktree(&root), None, "nothing is recorded");
}

#[gpui::test]
async fn a_group_leaf_starts_from_the_remote_group_branch_and_records_it_as_its_base(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let temp = TempDir::new().unwrap();
    let base = std::fs::canonicalize(temp.path()).unwrap();
    let root = base.join("work");
    let (real, main) = checkout_with_remote(&base);
    let tree = git(&real, &["rev-parse", "main^{tree}"]);
    let landed = git(
        &real,
        &["commit-tree", &tree, "-p", &main, "-m", "group work"],
    );
    let stale = git(&real, &["commit-tree", &tree, "-p", &main, "-m", "stale"]);
    git(
        &real,
        &["push", "-q", "origin", &format!("{landed}:refs/heads/g1")],
    );
    // A stale local copy of the group branch, which the start must not read.
    git(&real, &["update-ref", "refs/heads/g1", &stale]);
    engine_on(cx, &root, &real).await;

    let recorded = synced_start(cx, &real, Some("g1"))
        .await
        .expect("the leaf starts");

    let started = &recorded.record.started;
    assert_eq!(started.base.as_deref(), Some("g1"));
    assert_eq!(started.base_sha.as_deref(), Some(landed.as_str()));
    let worktree = PathBuf::from(&started.worktree);
    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), landed);
    assert_eq!(git(&real, &["rev-parse", "refs/heads/g1"]), stale);
}

#[gpui::test]
async fn a_group_leaf_whose_group_branch_is_not_on_the_remote_is_refused_as_missing(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let temp = TempDir::new().unwrap();
    let base = std::fs::canonicalize(temp.path()).unwrap();
    let root = base.join("work");
    let (real, main) = checkout_with_remote(&base);
    git(&real, &["update-ref", "refs/heads/g1", &main]);
    engine_on(cx, &root, &real).await;

    let refused = synced_start(cx, &real, Some("g1"))
        .await
        .err()
        .expect("the start is refused");

    assert_eq!(refused.reason, Some(FailureReason::GroupBranchMissing));
    assert!(refused.message.contains("no group branch g1"), "{refused}");
    assert_eq!(git(&real, &["branch", "--list", "backfill"]), "");
    assert_eq!(recorded_worktree(&root), None, "nothing is recorded");
}

#[gpui::test]
async fn a_group_leaf_started_on_a_runner_makes_the_missing_group_branch_from_the_default(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let temp = TempDir::new().unwrap();
    let base = std::fs::canonicalize(temp.path()).unwrap();
    let root = base.join("work");
    let (real, main) = checkout_with_remote(&base);
    let remote = base.join("remote.git");
    engine_on(cx, &root, &real).await;
    cx.update(|cx| RepositorySource::set_runner_label(Some("linux".to_string()), cx));

    let recorded = synced_start_ensuring(cx, &real, Some("g1"), true)
        .await
        .expect("the leaf starts once its group branch is made");

    let started = &recorded.record.started;
    assert_eq!(started.base.as_deref(), Some("g1"));
    assert_eq!(started.base_sha.as_deref(), Some(main.as_str()));
    assert_eq!(git(&remote, &["rev-parse", "refs/heads/g1"]), main);
    let worktree = PathBuf::from(&started.worktree);
    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), main);
    assert_eq!(recorded_worktree(&root), Some(started.worktree.clone()));
}
