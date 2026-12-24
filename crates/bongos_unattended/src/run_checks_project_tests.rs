//! The checks' reading of the Work tree against a real project repository (real SQLite state and
//! real git in a temporary folder): a task of an open project cannot be told from one of no project
//! before the work store's first snapshot, and the fingerprint parts of a run hold the head of each
//! of its trees, the task's state record and its `task.toml`.

#![cfg(unix)]

use std::path::Path;
use std::sync::Arc;

use bongos_project_repo::{
    Git, Identity, LoadedProject, Location, MAIN_BRANCH, ProjectRepo, ProjectRepositorySettings,
    StateApplyHooks, StateHandle, StateStore,
};
use bongos_work_engine::{WorkDirs, WorkSettings, WorkStore};
use fs::RealFs;
use gpui::{Entity, TestAppContext, UpdateGlobal as _};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::run_checks::*;
use crate::run_checks_tests::NoWorktrees;

struct Fixture {
    _temp: TempDir,
    base: std::path::PathBuf,
    store: Entity<WorkStore>,
    repo: ProjectRepo,
    _registration: gpui::Task<()>,
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The work store, enabled and with nothing read yet, in a temporary folder that also holds the
/// project repository `project-1` with the task `r1`, to be registered by [`register`].
async fn enabled_store(
    cx: &mut TestAppContext,
) -> (TempDir, std::path::PathBuf, Entity<WorkStore>) {
    cx.executor().allow_parking();
    let temp = TempDir::new().unwrap();
    let base = std::fs::canonicalize(temp.path()).unwrap();
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        cx.set_global(db::AppDatabase::test_new());
        WorkSettings::register(cx);
        ProjectRepositorySettings::register(cx);
        SettingsStore::update_global(cx, |settings, cx| {
            settings.update_user_settings(cx, |content| {
                content.work.get_or_insert_default().enabled = Some(true);
                content.project_repository.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    let real = Arc::new(RealFs::new(None, cx.executor()));
    cx.update(|cx| bongos_work_engine::init(real, WorkDirs::for_test(base.join("work")), cx));
    let store = cx.update(|cx| WorkStore::global(cx).unwrap());
    (temp, base, store)
}

/// A project repository with the task `r1`, its state store open, registered with the work store.
async fn register(cx: &mut TestAppContext, base: &Path) -> (ProjectRepo, gpui::Task<()>) {
    let folder = base.join("project");
    let location = Location {
        id: "project-1".to_string(),
        folder: folder.clone(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        state: folder.join("state"),
        files: folder.join("files"),
        remote: None,
        converted_from: None,
    };
    let definitions = location.repository.join("definitions");
    write(
        &definitions.join("project.toml"),
        "schema = 1\nid = \"project-1\"\ntitle = \"Repo project\"\n",
    );
    write(
        &definitions.join("task.toml"),
        "schema = 1\nid = \"g1\"\ngoal = \"Repo project\"\nkind = \"other\"\n\
         created = 2026-01-01T10:00:00Z\n\n[[todos]]\nid = \"g1-t\"\nname = \"do it\"\n",
    );
    write(
        &definitions.join("tasks/leaf/task.toml"),
        "schema = 1\nid = \"r1\"\ngoal = \"Repo leaf\"\nkind = \"other\"\n\
         created = 2026-01-01T10:00:00Z\n\n[[todos]]\nid = \"r1-t\"\nname = \"do it\"\n",
    );
    std::fs::create_dir_all(&location.state).unwrap();
    std::fs::create_dir_all(&location.files).unwrap();
    let git = Git::locate().expect("git is installed").isolated();
    git.init_repo(&location.repository, MAIN_BRANCH)
        .await
        .unwrap();
    git.commit_all(&location.repository, "create", &Identity::default())
        .await
        .unwrap();
    let writer =
        Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap());
    let repo = ProjectRepo::new(location, git).with_state(StateHandle::Writer(writer));
    let registration = cx.update(|cx| {
        bongos_work_engine::project_repos::register_project_repo(
            LoadedProject::new(repo.clone()),
            cx,
        )
    });
    (repo, registration)
}

/// Waits until the store has read the task `r1`.
async fn loaded(cx: &mut TestAppContext, store: &Entity<WorkStore>) {
    for _ in 0..200 {
        if store.read_with(cx, |store, _| {
            store
                .snapshot()
                .is_some_and(|tree| tree.task_by_id("r1").is_some())
        }) {
            return;
        }
        cx.executor()
            .timer(std::time::Duration::from_millis(50))
            .await;
    }
    panic!("the repository never loaded");
}

async fn fixture(cx: &mut TestAppContext) -> Fixture {
    let (temp, base, store) = enabled_store(cx).await;
    let (repo, registration) = register(cx, &base).await;
    loaded(cx, &store).await;
    Fixture {
        _temp: temp,
        base,
        store,
        repo,
        _registration: registration,
    }
}

// A reload re-enters a run before the work store read its first snapshot: the task of an open
// project cannot be told from one of no project then, so the check waits (an error) instead of
// owing nothing; once the tree is read the answer is known.
#[gpui::test]
async fn run_checks_the_evidence_waits_while_the_enabled_work_store_has_no_snapshot(
    cx: &mut TestAppContext,
) {
    let (_temp, base, store) = enabled_store(cx).await;
    let waiting = cx.update(|cx| in_a_project("r1", cx));
    let refused = waiting.unwrap_err();
    assert!(refused.contains("r1"), "{refused}");
    assert!(store.read_with(cx, |store, _| store.snapshot().is_none()));

    let (_repo, _registration) = register(cx, &base).await;
    loaded(cx, &store).await;
    assert_eq!(cx.update(|cx| in_a_project("r1", cx)), Ok(true));
    assert_eq!(cx.update(|cx| in_a_project("elsewhere", cx)), Ok(false));
}

// With no work store, or a disabled one, no task is in a project and the check owes nothing.
#[gpui::test]
async fn run_checks_the_evidence_tells_no_project_without_an_enabled_work_store(
    cx: &mut TestAppContext,
) {
    assert_eq!(cx.update(|cx| in_a_project("r1", cx)), Ok(false));
    let (_temp, _base, _store) = enabled_store(cx).await;
    cx.update(|cx| {
        SettingsStore::update_global(cx, |settings, cx| {
            settings.update_user_settings(cx, |content| {
                content.work.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    assert_eq!(cx.update(|cx| in_a_project("r1", cx)), Ok(false));
}

/// A git repository with one commit in a folder of `base`; its head.
async fn tree_with_a_commit(base: &Path, name: &str) -> (std::path::PathBuf, String) {
    let tree = base.join(name);
    std::fs::create_dir_all(&tree).unwrap();
    write(&tree.join("file.txt"), "text\n");
    let git = Git::locate().expect("git is installed").isolated();
    git.init_repo(&tree, MAIN_BRANCH).await.unwrap();
    git.commit_all(&tree, "first", &Identity::default())
        .await
        .unwrap();
    let head = git.rev_parse(&tree, "HEAD").await.unwrap();
    (tree, head)
}

// The fingerprint parts of a run of a task of an open project: the head of each tree (none for a
// folder with no commit), the task's `task.toml`, and no state record while the state has none.
#[gpui::test]
async fn run_checks_the_app_fingerprints_hold_the_tree_heads_and_the_task_definition(
    cx: &mut TestAppContext,
) {
    let fixture = fixture(cx).await;
    let (tree, head) = tree_with_a_commit(&fixture.base, "tree-1").await;
    let bare = fixture.base.join("no-repository");
    std::fs::create_dir_all(&bare).unwrap();
    let engine = cx.update(|_| {
        bongos_workflow::WorkflowEngine::with_lifecycle(
            bongos_workflow_model::LayerDirs::default(),
            bongos_workflow::lifecycle::Lifecycle::new(
                Box::new(bongos_workflow::runtime::fake::FakeRunner::new())
                    as bongos_workflow::EngineRunner,
                Box::new(NoWorktrees),
                bongos_workflow::WorkflowsSettings::default(),
            ),
        )
    });
    let run = bongos_workflow::RunRef::for_test("run-1", Some("r1"), vec![tree, bare], engine);
    let parts = cx
        .update(|cx| SystemFingerprints.parts(&run, cx))
        .await
        .expect("a task of an open project has parts");
    assert_eq!(parts.heads, vec![Some(head), None]);
    let definition = String::from_utf8(parts.definition.expect("the task.toml is read")).unwrap();
    assert!(definition.contains("id = \"r1\""), "{definition}");
    assert_eq!(parts.state_record, None);
    let _ = (&fixture.store, &fixture.repo);
}
