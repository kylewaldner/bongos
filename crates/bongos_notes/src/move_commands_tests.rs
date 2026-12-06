//! Tests of `notes: move to project` and `notes: move to task` in a window with a Work store over
//! a temporary tree: the note keeps its visibility in the target from before its file is there,
//! the source keeps nothing behind, and a refused target write moves nothing.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ::fs::RealFs;
use bongos_notes_model::{Entry, scan};
use bongos_project_repo::{
    Git, Identity, LoadedProject, Location, MAIN_BRANCH, ProjectRepo, StateApplyHooks, StateHandle,
    StateStore,
};
use bongos_work::model::PersonAtKeyboard;
use bongos_work::model::commands::{self, Context as WorkContext};
use bongos_work::{Focus, WorkDirs, WorkStore, WriteError, WriteOutcome};
use bongos_work_model::artifacts::{shared_artifacts, task_artifacts};
use bongos_work_model::notes::default_note;
use bongos_work_model::{Artifact, Visibility};
use gpui::{App, BorrowAppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use project::Project;
use settings::SettingsStore;
use tempfile::TempDir;
use workspace::{AppState, MinibufferRouting, MultiWorkspace, Workspace};

use crate::move_commands::{Destination, move_entry};
use crate::rewriters::{ReferenceRewriter, add_reference_rewriter};
use crate::scope::{Scope, resolve};

fn task_toml(id: &str, goal: &str, extra: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"pr-ship\"\nstatus = \"open\"\n\
         created = 2020-01-01T10:00:00Z\n{extra}"
    )
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// An `artifacts.toml` with one entry per (path, visibility, description).
fn artifacts_toml(entries: &[(&str, &str, &str)]) -> String {
    let mut text = "schema = 1\n".to_string();
    for (path, visibility, description) in entries {
        text.push_str(&format!(
            "\n[[artifact]]\npath = \"{path}\"\ndescription = \"{description}\"\n\
             visibility = \"{visibility}\"\n"
        ));
    }
    text
}

struct Scene {
    _workspace: Entity<Workspace>,
    store: Entity<WorkStore>,
    messages: Rc<RefCell<Vec<String>>>,
    project_dir: PathBuf,
    leaf_dir: PathBuf,
    leaf_id: &'static str,
    cx: VisualTestContext,
    _registration: Option<gpui::Task<()>>,
    _temp: TempDir,
}

async fn wait_until(
    cx: &mut VisualTestContext,
    what: &str,
    check: impl Fn(&mut VisualTestContext) -> bool,
) {
    for _ in 0..1200 {
        cx.run_until_parked();
        if check(cx) {
            return;
        }
        cx.executor().timer(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

/// A window whose notes commands are on, over a Work store rooted in `root`.
async fn window(
    cx: &mut TestAppContext,
    root: PathBuf,
) -> (
    Entity<Workspace>,
    Entity<WorkStore>,
    Rc<RefCell<Vec<String>>>,
    VisualTestContext,
) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_emacs::init(cx);
        bongos_minibuffer::init(cx);
        crate::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store
                .set_user_settings(
                    r#"{
                        "notes": { "enabled": true },
                        "work": { "enabled": true },
                        "project_repository": { "enabled": false }
                    }"#,
                    cx,
                )
                .result()
                .unwrap();
        });
        app_state
    });
    let real_fs = Arc::new(RealFs::new(None, cx.executor()));
    let store = cx.update(|cx| {
        bongos_work::init(real_fs, WorkDirs::for_test(root), cx);
        WorkStore::global(cx).unwrap()
    });
    let messages = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let messages = messages.clone();
        cx.default_global::<MinibufferRouting>()
            .set_message_hook(Some(Rc::new(move |_, _, text, _| {
                messages.borrow_mut().push(text.to_string());
                true
            })));
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        crate::register(workspace);
        window.focus(&workspace.focus_handle(cx), cx);
    });
    wait_until(&mut cx, "the first load", |cx| {
        store.read_with(cx, |store, _| store.snapshot().is_some())
    })
    .await;
    (workspace, store, messages, cx)
}

fn focus(cx: &mut VisualTestContext, id: &str) {
    let id = id.to_string();
    cx.update(|_, cx| {
        let focus = Focus::global(cx).expect("the focus exists");
        focus.update(cx, |focus, cx| focus.set(Some(id), cx));
    });
}

/// An old-format project `invoicing` (top group `g1`, `project_extra` added to its `task.toml`)
/// with the leaf `backfill` (`l1`), focused. `setup` writes notes into the project and leaf
/// directories before the store first reads them.
async fn scene(
    cx: &mut TestAppContext,
    project_extra: &str,
    setup: impl FnOnce(&Path, &Path),
) -> Scene {
    cx.executor().allow_parking();
    let temp = TempDir::new().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap().join("work");
    let project_dir = bongos_work_model::layout::project_dir(&root, "invoicing");
    write(
        &bongos_work_model::layout::project_file(&project_dir),
        "schema = 1\ntitle = \"Invoicing\"\n",
    );
    write(
        &bongos_work_model::layout::task_file(&project_dir),
        &task_toml("g1", "Invoicing", project_extra),
    );
    let leaf_dir = bongos_work_model::layout::child_dir(&project_dir, "backfill");
    write(
        &bongos_work_model::layout::task_file(&leaf_dir),
        &task_toml("l1", "Backfill", ""),
    );
    setup(&project_dir, &leaf_dir);
    let (workspace, store, messages, mut cx) = window(cx, root).await;
    focus(&mut cx, "l1");
    Scene {
        _workspace: workspace,
        store,
        messages,
        project_dir,
        leaf_dir,
        leaf_id: "l1",
        cx,
        _registration: None,
        _temp: temp,
    }
}

/// A new-format project: a project repository with the top group `g1` and the leaf `r1`,
/// registered with the store, `r1` focused, both task folders on disk.
async fn repo_scene(cx: &mut TestAppContext) -> Scene {
    cx.executor().allow_parking();
    let temp = TempDir::new().unwrap();
    let base = fs::canonicalize(temp.path()).unwrap();
    let (workspace, store, messages, mut cx) = window(cx, base.join("work")).await;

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
    let definition = |id: &str, goal: &str| {
        format!(
            "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"other\"\n\
             created = 2026-01-01T10:00:00Z\n\n[[todos]]\nid = \"{id}-t\"\nname = \"do it\"\n"
        )
    };
    write(
        &definitions.join("project.toml"),
        "schema = 1\nid = \"project-1\"\ntitle = \"Repo project\"\n",
    );
    write(
        &definitions.join("task.toml"),
        &definition("g1", "Repo project"),
    );
    write(
        &definitions.join("tasks/leaf/task.toml"),
        &definition("r1", "Repo leaf"),
    );
    fs::create_dir_all(&location.state).unwrap();
    fs::create_dir_all(&location.files).unwrap();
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
    let registration =
        cx.update(|_, cx| bongos_work::register_project_repo(LoadedProject::new(repo), cx));
    let loaded = store.clone();
    wait_until(&mut cx, "the repository's project", move |cx| {
        loaded.read_with(cx, |store, _| {
            store
                .snapshot()
                .is_some_and(|tree| tree.task_by_id("r1").is_some())
        })
    })
    .await;
    let (project_dir, leaf_dir) = store.read_with(&cx, |store, _| {
        let tree = store.snapshot().unwrap();
        (
            tree.task_by_id("g1").unwrap().dir.clone(),
            tree.task_by_id("r1").unwrap().dir.clone(),
        )
    });
    fs::create_dir_all(&project_dir).unwrap();
    fs::create_dir_all(&leaf_dir).unwrap();
    focus(&mut cx, "r1");
    Scene {
        _workspace: workspace,
        store,
        messages,
        project_dir,
        leaf_dir,
        leaf_id: "r1",
        cx,
        _registration: Some(registration),
        _temp: temp,
    }
}

fn keyboard() -> WorkContext {
    WorkContext::at_keyboard(PersonAtKeyboard::for_test())
}

impl Scene {
    fn messages(&self) -> Vec<String> {
        self.messages.borrow().clone()
    }

    async fn wait_message(&mut self, text: &str) {
        let messages = self.messages.clone();
        wait_until(&mut self.cx, text, move |_| {
            messages.borrow().iter().any(|message| message == text)
        })
        .await;
    }

    async fn wait_any_message(&mut self) -> String {
        let messages = self.messages.clone();
        wait_until(&mut self.cx, "a message", move |_| {
            !messages.borrow().is_empty()
        })
        .await;
        self.messages()[0].clone()
    }

    /// The task scope (`task`) or the project scope of the focused leaf.
    fn scope(&mut self, task: bool) -> Scope {
        let leaf_id = self.leaf_id;
        self.store.read_with(&self.cx, |store, _| {
            let tree = store.snapshot().unwrap();
            let scopes = resolve(&tree, Some(leaf_id), None);
            if task {
                scopes.task.unwrap()
            } else {
                scopes.projects[0].clone()
            }
        })
    }

    fn entry(scope: &Scope, path: &str) -> Entry {
        scan(scope.directory.parent().unwrap())
            .entries
            .into_iter()
            .find(|entry| entry.path == path)
            .unwrap_or_else(|| panic!("{path} is listed"))
    }

    /// Moves the note `path` of the leaf to the project.
    fn move_to_project(&mut self, path: &str) {
        let source = self.scope(true);
        let entry = Self::entry(&source, path);
        self.cx
            .update(|window, cx| move_entry(&source, &entry, Destination::Project, window, cx));
    }

    /// The merged artifact `key` of the task in `dir`, as the store's snapshot has it.
    fn artifact(&mut self, dir: &Path, key: &str) -> Option<Artifact> {
        artifact_in(&self.store, dir, key, &self.cx)
    }

    /// Writes the note `notes/<name>` of the task `id` (in `dir`) with its entry, on the writer.
    async fn put_note(&mut self, id: &'static str, dir: &Path, name: &str, visibility: Visibility) {
        let key = format!("notes/{name}");
        let file = dir.join(&key);
        let text = format!("# {name}\n");
        let written = self.store.update(&mut self.cx, |store, cx| {
            store.write_with_files(
                keyboard(),
                move |tree, ctx| commands::artifact_set_entry(tree, ctx, id, &key, visibility, ""),
                move || {
                    write(&file, &text);
                    Ok::<_, WriteError>(())
                },
                cx,
            )
        });
        let (outcome, value) = written.await.expect("the note is written");
        assert!(matches!(outcome, WriteOutcome::Applied(_)), "{outcome:?}");
        assert_eq!(value, Some(()));
    }
}

fn artifact_in(
    store: &Entity<WorkStore>,
    dir: &Path,
    key: &str,
    cx: &impl gpui::AppContext,
) -> Option<Artifact> {
    store.read_with(cx, |store, _| {
        let tree = store.snapshot()?;
        task_artifacts(tree.task_by_dir(dir)?)
            .artifacts
            .into_iter()
            .find(|artifact| artifact.path == key)
    })
}

#[gpui::test]
async fn a_human_only_task_note_is_human_only_in_the_project_before_its_file_appears(
    cx: &mut TestAppContext,
) {
    let mut scene = scene(cx, "", |_, leaf| {
        write(&leaf.join("notes/spec.md"), "# Spec\n\nsecret\n");
        write(
            &bongos_work_model::layout::artifacts_file(leaf),
            &artifacts_toml(&[("notes/spec.md", "human-only", "Secret plan")]),
        );
    })
    .await;
    // Every snapshot the store publishes from now on: how the project lists the note.
    let seen: Rc<RefCell<Vec<Option<Visibility>>>> = Rc::default();
    let observer = {
        let seen = seen.clone();
        let project_dir = scene.project_dir.clone();
        scene.cx.update(|_, cx: &mut App| {
            cx.observe(&scene.store, move |store, cx| {
                let listed = store.read(cx).snapshot().and_then(|tree| {
                    task_artifacts(tree.task_by_dir(&project_dir)?)
                        .artifacts
                        .into_iter()
                        .find(|artifact| artifact.path == "notes/spec.md")
                });
                if let Some(artifact) = listed {
                    seen.borrow_mut().push(artifact.visibility);
                }
            })
        })
    };

    scene.move_to_project("notes/spec.md");
    scene.wait_message("Moved spec.md to Invoicing").await;
    drop(observer);

    assert!(scene.project_dir.join("notes/spec.md").exists());
    let seen = seen.borrow().clone();
    assert!(!seen.is_empty(), "the project lists the moved note");
    assert!(
        seen.iter()
            .all(|visibility| *visibility == Some(Visibility::HumanOnly)),
        "{seen:?}"
    );
    let project_dir = scene.project_dir.clone();
    let artifact = scene.artifact(&project_dir, "notes/spec.md").unwrap();
    assert_eq!(artifact.visibility, Some(Visibility::HumanOnly));
    assert_eq!(artifact.description, "Secret plan");
    let moved = scene.project_dir.join("notes/spec.md");
    assert!(
        !shared_artifacts(&scene.project_dir)
            .iter()
            .any(|shared| shared.path == moved),
        "an agent of the project never gets the note"
    );
}

#[cfg(unix)]
#[gpui::test]
async fn a_share_right_after_a_move_on_a_new_format_target_keeps_the_moved_note_human_only(
    cx: &mut TestAppContext,
) {
    let mut scene = repo_scene(cx).await;
    let (leaf_dir, project_dir) = (scene.leaf_dir.clone(), scene.project_dir.clone());
    scene
        .put_note("r1", &leaf_dir, "secret.md", Visibility::HumanOnly)
        .await;
    scene
        .put_note("g1", &project_dir, "other.md", Visibility::HumanOnly)
        .await;

    let source = scene.scope(true);
    let entry = Scene::entry(&source, "notes/secret.md");
    let share = scene.cx.update(|window, cx| {
        move_entry(&source, &entry, Destination::Project, window, cx);
        // Queued right behind the move, before any reload or watcher event could run.
        WorkStore::global(cx).unwrap().update(cx, |store, cx| {
            store.write(
                keyboard(),
                |tree, ctx| commands::artifact_share(tree, ctx, "g1", "notes/other.md"),
                cx,
            )
        })
    });
    share.await.expect("the share applies");
    scene.wait_message("Moved secret.md to Repo project").await;

    let moved = scene.artifact(&project_dir, "notes/secret.md").unwrap();
    assert_eq!(moved.visibility, Some(Visibility::HumanOnly));
    let other = scene.artifact(&project_dir, "notes/other.md").unwrap();
    assert_eq!(other.visibility, Some(Visibility::Shared));
    assert!(!leaf_dir.join("notes/secret.md").exists());
}

#[gpui::test]
async fn a_shared_note_stays_shared(cx: &mut TestAppContext) {
    // The project hides new files, so only the carried entry can make the note shared there.
    let mut scene = scene(cx, "default_visibility = \"human-only\"\n", |_, leaf| {
        write(&leaf.join("notes/spec.md"), "# Spec\n");
        write(
            &bongos_work_model::layout::artifacts_file(leaf),
            &artifacts_toml(&[("notes/spec.md", "shared", "Shared plan")]),
        );
    })
    .await;
    scene.move_to_project("notes/spec.md");
    scene.wait_message("Moved spec.md to Invoicing").await;
    let project_dir = scene.project_dir.clone();
    let artifact = scene.artifact(&project_dir, "notes/spec.md").unwrap();
    assert_eq!(artifact.visibility, Some(Visibility::Shared));
    assert_eq!(artifact.description, "Shared plan");
    let moved = scene.project_dir.join("notes/spec.md");
    assert!(
        shared_artifacts(&scene.project_dir)
            .iter()
            .any(|shared| shared.path == moved)
    );
}

#[gpui::test]
async fn the_moved_default_leaves_the_source_with_none(cx: &mut TestAppContext) {
    let mut scene = scene(cx, "", |_, leaf| {
        write(&leaf.join("notes/task.md"), "# Backfill\n");
        write(&leaf.join("notes/other.md"), "# Other\n");
        write(
            &leaf.join("notes/.notes.toml"),
            "schema = 1\ndefault = \"task.md\"\n",
        );
    })
    .await;
    assert_eq!(
        default_note(&scene.leaf_dir),
        Some(scene.leaf_dir.join("notes/task.md"))
    );
    scene.move_to_project("notes/task.md");
    scene.wait_message("Moved task.md to Invoicing").await;
    assert!(scene.project_dir.join("notes/task.md").exists());
    assert_eq!(default_note(&scene.leaf_dir), None);
    assert_eq!(
        default_note(&scene.project_dir),
        None,
        "the target never becomes the default by a move"
    );
}

#[gpui::test]
async fn no_stub_remains(cx: &mut TestAppContext) {
    let mut scene = scene(cx, "", |_, leaf| {
        write(&leaf.join("notes/spec.md"), "# Spec\n\nbody\n");
        write(
            &leaf.join("notes/.spec.md.notion.toml"),
            "url = \"https://www.notion.so/acme/Spec-0123456789abcdef\"\n",
        );
    })
    .await;
    scene.move_to_project("notes/spec.md");
    scene.wait_message("Moved spec.md to Invoicing").await;
    let left: Vec<String> = fs::read_dir(scene.leaf_dir.join("notes"))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(left.is_empty(), "the source keeps nothing: {left:?}");
    assert!(scan(&scene.leaf_dir).entries.is_empty());
    assert_eq!(
        fs::read_to_string(scene.project_dir.join("notes/spec.md")).unwrap(),
        "# Spec\n\nbody\n"
    );
    assert!(
        scene
            .project_dir
            .join("notes/.spec.md.notion.toml")
            .exists()
    );
}

#[gpui::test]
async fn a_taken_name_gets_a_suffix(cx: &mut TestAppContext) {
    let mut scene = scene(cx, "", |project, leaf| {
        write(&project.join("notes/spec.md"), "# Theirs\n");
        write(&leaf.join("notes/spec.md"), "# Mine\n");
        write(
            &bongos_work_model::layout::artifacts_file(leaf),
            &artifacts_toml(&[("notes/spec.md", "human-only", "")]),
        );
    })
    .await;
    scene.move_to_project("notes/spec.md");
    scene
        .wait_message("Moved spec.md to Invoicing as spec-2.md")
        .await;
    assert_eq!(
        fs::read_to_string(scene.project_dir.join("notes/spec.md")).unwrap(),
        "# Theirs\n"
    );
    assert_eq!(
        fs::read_to_string(scene.project_dir.join("notes/spec-2.md")).unwrap(),
        "# Mine\n"
    );
    let project_dir = scene.project_dir.clone();
    let artifact = scene.artifact(&project_dir, "notes/spec-2.md").unwrap();
    assert_eq!(artifact.visibility, Some(Visibility::HumanOnly));
}

#[gpui::test]
async fn a_refused_target_write_moves_nothing(cx: &mut TestAppContext) {
    let mut scene = scene(cx, "", |project, leaf| {
        // A project file that does not parse puts the project's top group under the write guard.
        write(
            &bongos_work_model::layout::project_file(project),
            "schema = [not toml\n",
        );
        write(&leaf.join("notes/spec.md"), "# Spec\n");
    })
    .await;
    scene.move_to_project("notes/spec.md");
    let message = scene.wait_any_message().await;
    // The write guard's refusal, from the writer's turn.
    assert!(message.contains("project.toml"), "{message}");
    assert_eq!(
        fs::read_to_string(scene.leaf_dir.join("notes/spec.md")).unwrap(),
        "# Spec\n"
    );
    assert!(!scene.project_dir.join("notes").exists());
    assert!(!bongos_work_model::layout::artifacts_file(&scene.project_dir).exists());
}

struct Recorder(Arc<Mutex<Vec<(PathBuf, PathBuf, PathBuf)>>>);

impl ReferenceRewriter for Recorder {
    fn rewrite(&self, scope_dir: &Path, old: &Path, new: &Path, _: &mut App) {
        self.0.lock().unwrap().push((
            scope_dir.to_path_buf(),
            old.to_path_buf(),
            new.to_path_buf(),
        ));
    }
}

#[gpui::test]
async fn a_registered_rewriter_gets_the_old_and_new_paths(cx: &mut TestAppContext) {
    let mut scene = scene(cx, "", |_, leaf| {
        write(&leaf.join("notes/spec.md"), "# Spec\n");
    })
    .await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorder = Arc::new(Recorder(calls.clone()));
    scene
        .cx
        .update(|_, cx| add_reference_rewriter(recorder, cx));
    scene.move_to_project("notes/spec.md");
    scene.wait_message("Moved spec.md to Invoicing").await;
    assert_eq!(
        *calls.lock().unwrap(),
        vec![(
            scene.leaf_dir.clone(),
            scene.leaf_dir.join("notes/spec.md"),
            scene.project_dir.join("notes/spec.md"),
        )]
    );
}
