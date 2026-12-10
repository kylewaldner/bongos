//! Tests of the commands that change a note: rename, rename file, delete and set default. They
//! run against the real file system, because the Work store's writer works on real files, with
//! parking allowed so the writer's thread can finish.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ::fs::RealFs;
use bongos_minibuffer::{SessionView, minibuffer_for_window};
use bongos_notes_model::{Entry, scan};
use bongos_work::{WorkDirs, WorkStore};
use bongos_work_model::Visibility;
use bongos_work_model::artifacts::task_artifacts;
use bongos_work_model::layout;
use db::AppDatabase;
use editor::Editor;
use gpui::{
    BorrowAppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext, WindowHandle,
};
use project::{Project, ProjectPath};
use settings::SettingsStore;
use tempfile::TempDir;
use workspace::{MultiWorkspace, Workspace};
use zed_actions::minibuffer;

use crate::edit_commands::{
    DEFAULT_PROMPT, HUMAN_ONLY_TRASHED_MESSAGE, TITLE_PROMPT, delete, delete_prompt, rename,
    rename_note_file, save_first_message,
};
use crate::list::scope_dir;
use crate::scope::{Scope, scope_of};

struct Env {
    cx: VisualTestContext,
    workspace: Entity<Workspace>,
    /// The leaf task's directory, which holds `notes/`.
    leaf: PathBuf,
    _temp: TempDir,
}

fn task_toml(id: &str, goal: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"pr-ship\"\nstatus = \"open\"\n\
         created = 2020-01-01T10:00:00Z\n"
    )
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A project with one leaf task `l1`, the given files under its `notes/`, and a loaded Work store.
async fn env(cx: &mut TestAppContext, files: &[(&str, &str)]) -> Env {
    cx.executor().allow_parking();
    let temp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap().join("work");
    let project_dir = layout::project_dir(&root, "invoicing");
    write(
        &layout::project_file(&project_dir),
        "schema = 1\ntitle = \"Invoicing\"\nrepositories = [\"invoicing\"]\n",
    );
    write(
        &layout::task_file(&project_dir),
        &task_toml("g1", "Invoicing"),
    );
    let leaf = layout::child_dir(&project_dir, "backfill");
    write(&layout::task_file(&leaf), &task_toml("l1", "Backfill"));
    for (name, text) in files {
        if let Some(artifacts) = name.strip_prefix("task:") {
            write(&leaf.join(artifacts), text);
        } else {
            write(&leaf.join("notes").join(name), text);
        }
    }
    let real_fs = Arc::new(RealFs::new(None, cx.executor()));
    let app_state = cx.update(|cx| {
        let app_state = workspace::AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        bongos_emacs::init(cx);
        bongos_minibuffer::init(cx);
        cx.set_global(AppDatabase::test_new());
        crate::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store
                .set_user_settings(
                    r#"{ "notes": { "enabled": true }, "work": { "enabled": true },
                         "project_repository": { "enabled": false } }"#,
                    cx,
                )
                .result()
                .unwrap();
        });
        bongos_work::init(real_fs.clone(), WorkDirs::for_test(root.clone()), cx);
        app_state
    });
    drop(app_state);
    let project = Project::test(real_fs, [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    let mut env = Env {
        cx,
        workspace,
        leaf,
        _temp: temp,
    };
    until(&mut env, "the Work tree", |env| {
        env.cx.read(|cx| {
            WorkStore::global(cx).is_some_and(|store| store.read(cx).snapshot().is_some())
        })
    })
    .await;
    env
}

/// Waits until `condition` holds; the budget only guards against a hang on a loaded runner.
async fn until(env: &mut Env, what: &str, condition: impl Fn(&mut Env) -> bool) {
    for _ in 0..1200 {
        env.cx.run_until_parked();
        if condition(env) {
            return;
        }
        env.cx.executor().timer(Duration::from_millis(50)).await;
    }
    let said = echoed(env);
    panic!("timed out waiting for {what} (echo: {said:?})");
}

fn notes(env: &Env) -> PathBuf {
    env.leaf.join("notes")
}

fn scope(env: &mut Env) -> Scope {
    env.cx.read(|cx| {
        let tree = WorkStore::global(cx).unwrap().read(cx).snapshot().unwrap();
        let task = tree.task_by_dir(&env.leaf).expect("the leaf task");
        scope_of(task, &tree)
    })
}

fn entry(env: &Env, path: &str) -> Entry {
    scan(&env.leaf)
        .entries
        .into_iter()
        .find(|entry| entry.path == path)
        .unwrap_or_else(|| panic!("a note at {path}"))
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn echoed(env: &mut Env) -> Option<String> {
    let strip = env
        .cx
        .update(|window, cx| minibuffer_for_window(window.window_handle(), cx))
        .expect("the window has a strip");
    strip.read_with(&env.cx, |strip, _| {
        strip
            .messages()
            .into_iter()
            .next()
            .map(|line| line.text.to_string())
    })
}

/// The prompt of the open question, if there is one.
fn prompt(env: &mut Env) -> Option<String> {
    env.cx.read(|cx| {
        let view = env.workspace.read(cx).active_modal::<SessionView>(cx)?;
        Some(view.read(cx).prompt_text().to_string())
    })
}

/// Types `text` into the open question and answers it.
fn answer(env: &mut Env, text: &str) {
    env.cx.simulate_input(text);
    env.cx.dispatch_action(minibuffer::Confirm);
    env.cx.run_until_parked();
}

fn cancel(env: &mut Env) {
    env.cx.dispatch_action(minibuffer::Cancel);
    env.cx.run_until_parked();
}

async fn open_note(env: &mut Env, path: &Path) -> Entity<Editor> {
    let project = env.workspace.read_with(&env.cx, |w, _| w.project().clone());
    let (worktree, rel) = project
        .update(&mut env.cx, |project, cx| {
            project.find_or_create_worktree(path, true, cx)
        })
        .await
        .unwrap();
    let worktree_id = worktree.read_with(&env.cx, |worktree, _| worktree.id());
    let item = env
        .workspace
        .update_in(&mut env.cx, |workspace, window, cx| {
            workspace.open_path(
                ProjectPath {
                    worktree_id,
                    path: rel,
                },
                None,
                true,
                window,
                cx,
            )
        })
        .await
        .unwrap();
    item.downcast::<Editor>().expect("an editor")
}

fn editor_text(env: &Env, editor: &Entity<Editor>) -> String {
    editor.read_with(&env.cx, |editor, cx| editor.text(cx))
}

/// The paths the tabs of the active pane show, in order.
fn tab_paths(env: &Env) -> Vec<PathBuf> {
    env.cx.read(|cx| {
        let workspace = env.workspace.read(cx);
        let project = workspace.project().read(cx);
        workspace
            .active_pane()
            .read(cx)
            .items()
            .filter_map(|item| {
                let project_path = item.project_path(cx)?;
                project.absolute_path(&project_path, cx)
            })
            .collect()
    })
}

fn run(
    env: &mut Env,
    scope: &Scope,
    entry: &Entry,
    command: fn(&Scope, &Entry, &mut gpui::Window, &mut gpui::App),
) {
    env.cx
        .update(|window, cx| command(scope, entry, window, cx));
    env.cx.run_until_parked();
}

#[gpui::test]
async fn rename_keeps_the_path_and_an_open_clean_editor_shows_the_new_heading(
    cx: &mut TestAppContext,
) {
    let mut env = env(cx, &[("plan.md", "# Plan\n\nThe body.\n")]).await;
    let path = notes(&env).join("plan.md");
    let editor = open_note(&mut env, &path).await;
    let (scope, note) = (scope(&mut env), entry(&env, "notes/plan.md"));

    run(&mut env, &scope, &note, rename);
    assert_eq!(prompt(&mut env).as_deref(), Some(TITLE_PROMPT));
    answer(&mut env, "Roadmap");

    until(&mut env, "the heading", |_| {
        read(&path) == "# Roadmap\n\nThe body.\n"
    })
    .await;
    assert_eq!(entry(&env, "notes/plan.md").title, "Roadmap");
    until(&mut env, "the editor to reload", |env| {
        editor_text(env, &editor) == "# Roadmap\n\nThe body.\n"
    })
    .await;
    let names: Vec<_> = fs::read_dir(notes(&env))
        .unwrap()
        .map(|item| item.unwrap().file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from("plan.md")]);
}

#[gpui::test]
async fn rename_file_moves_file_sidecar_and_default_and_keeps_a_human_only_note_human_only(
    cx: &mut TestAppContext,
) {
    let mut env = env(
        cx,
        &[
            ("other.md", "# Other\n"),
            ("task.md", "# Task\n\nBody.\n"),
            (".task.md.notion.toml", "url = \"https://example.com/p\"\n"),
            (".notes.toml", "schema = 1\ndefault = \"task.md\"\n"),
            (
                "task:artifacts.toml",
                "schema = 1\n\n[[artifact]]\npath = \"notes/task.md\"\n\
                 description = \"The task note\"\nvisibility = \"human-only\"\n",
            ),
        ],
    )
    .await;
    let old = notes(&env).join("task.md");
    let new = notes(&env).join("sprint-plan.md");
    let other = notes(&env).join("other.md");
    let _other = open_note(&mut env, &other).await;
    let _editor = open_note(&mut env, &old).await;
    assert_eq!(
        tab_paths(&env),
        vec![notes(&env).join("other.md"), old.clone()]
    );
    let (scope, note) = (scope(&mut env), entry(&env, "notes/task.md"));

    run(&mut env, &scope, &note, rename_note_file);
    answer(&mut env, "Sprint Plan");

    until(&mut env, "the file to move", |_| new.exists()).await;
    assert!(!old.exists());
    assert_eq!(read(&new), "# Sprint Plan\n\nBody.\n");
    assert!(notes(&env).join(".sprint-plan.md.notion.toml").exists());
    assert!(!notes(&env).join(".task.md.notion.toml").exists());
    assert!(read(&notes(&env).join(".notes.toml")).contains("sprint-plan.md"));
    until(&mut env, "the manifest entry", |env| {
        env.cx.read(|cx| {
            let tree = WorkStore::global(cx).unwrap().read(cx).snapshot().unwrap();
            let task = tree.task_by_dir(&env.leaf).unwrap();
            task_artifacts(task).artifacts.iter().any(|artifact| {
                artifact.path == "notes/sprint-plan.md"
                    && artifact.visibility == Some(Visibility::HumanOnly)
                    && artifact.description == "The task note"
            })
        })
    })
    .await;
    until(&mut env, "the tab to reopen at the same index", |env| {
        tab_paths(env) == vec![notes(env).join("other.md"), new.clone()]
    })
    .await;
    assert_eq!(scope_dir(&scope), env.leaf);
}

#[gpui::test]
async fn a_dirty_buffer_refuses_rename_and_rename_file(cx: &mut TestAppContext) {
    let mut env = env(cx, &[("plan.md", "# Plan\n")]).await;
    let path = notes(&env).join("plan.md");
    let editor = open_note(&mut env, &path).await;
    editor.update_in(&mut env.cx, |editor, window, cx| {
        editor.insert("unsaved ", window, cx)
    });
    let (scope, note) = (scope(&mut env), entry(&env, "notes/plan.md"));

    for command in [rename as fn(&_, &_, &mut _, &mut _), rename_note_file] {
        run(&mut env, &scope, &note, command);
        assert_eq!(echoed(&mut env), Some(save_first_message("plan.md")));
        assert_eq!(prompt(&mut env), None, "no question is asked");
    }
    assert_eq!(save_first_message("plan.md"), "Save plan.md first.");
    assert_eq!(read(&path), "# Plan\n");
}

#[gpui::test]
async fn delete_no_and_a_cancel_keep_everything(cx: &mut TestAppContext) {
    let mut env = env(
        cx,
        &[("plan.md", "# Plan\n"), (".plan.md.notion.toml", "x = 1\n")],
    )
    .await;
    let (scope, note) = (scope(&mut env), entry(&env, "notes/plan.md"));

    run(&mut env, &scope, &note, delete);
    assert_eq!(prompt(&mut env), Some(delete_prompt("Plan")));
    assert_eq!(delete_prompt("Plan"), "Delete note \"Plan\"? (yes or no) ");
    answer(&mut env, "no");
    run(&mut env, &scope, &note, delete);
    cancel(&mut env);

    env.cx.run_until_parked();
    assert_eq!(read(&notes(&env).join("plan.md")), "# Plan\n");
    assert!(notes(&env).join(".plan.md.notion.toml").exists());
    assert!(!notes(&env).join(".trash").exists());
}

#[gpui::test]
async fn delete_yes_moves_the_note_to_trash_and_it_leaves_the_list(cx: &mut TestAppContext) {
    let mut env = env(
        cx,
        &[
            ("plan.md", "# Plan\n"),
            (".plan.md.notion.toml", "x = 1\n"),
            ("keep.md", "# Keep\n"),
            (
                "task:artifacts.toml",
                "schema = 1\n\n[[artifact]]\npath = \"notes/plan.md\"\n\
                 description = \"The plan\"\nvisibility = \"human-only\"\n",
            ),
        ],
    )
    .await;
    let path = notes(&env).join("plan.md");
    let _editor = open_note(&mut env, &path).await;
    let (scope, note) = (scope(&mut env), entry(&env, "notes/plan.md"));

    run(&mut env, &scope, &note, delete);
    answer(&mut env, "yes");

    until(&mut env, "the move to .trash", |env| {
        notes(env).join(".trash/plan.md").exists()
    })
    .await;
    assert!(!path.exists());
    assert_eq!(read(&notes(&env).join(".trash/plan.md")), "# Plan\n");
    assert!(notes(&env).join(".trash/.plan.md.notion.toml").exists());
    let titles: Vec<String> = scan(&env.leaf)
        .entries
        .into_iter()
        .map(|entry| entry.title)
        .collect();
    assert_eq!(titles, vec!["Keep".to_string()]);
    until(&mut env, "the human-only echo", |env| {
        echoed(env).as_deref() == Some(HUMAN_ONLY_TRASHED_MESSAGE)
    })
    .await;
    until(&mut env, "the editor to close", |env| {
        tab_paths(env).is_empty()
    })
    .await;
}

#[gpui::test]
async fn deleting_the_default_asks_and_sets_the_chosen_one(cx: &mut TestAppContext) {
    let mut env = env(
        cx,
        &[
            ("task.md", "# Task\n"),
            ("alpha.md", "# Alpha\n"),
            ("beta.md", "# Beta\n"),
            (".notes.toml", "schema = 1\ndefault = \"task.md\"\n"),
        ],
    )
    .await;
    let (scope, note) = (scope(&mut env), entry(&env, "notes/task.md"));

    run(&mut env, &scope, &note, delete);
    assert_eq!(prompt(&mut env).as_deref(), Some(DEFAULT_PROMPT));
    cancel(&mut env);
    assert_eq!(prompt(&mut env), None, "a cancel ends the whole delete");
    assert!(notes(&env).join("task.md").exists());

    run(&mut env, &scope, &note, delete);
    answer(&mut env, "Beta");
    assert_eq!(prompt(&mut env), Some(delete_prompt("Task")));
    answer(&mut env, "yes");

    until(&mut env, "the move to .trash", |env| {
        notes(env).join(".trash/task.md").exists()
    })
    .await;
    until(&mut env, "the new default", |env| {
        read(&notes(env).join(".notes.toml")).contains("beta.md")
    })
    .await;
    assert!(!notes(&env).join("task.md").exists());
    assert!(notes(&env).join("alpha.md").exists());
}

#[gpui::test]
async fn deleting_a_link_removes_only_its_record(cx: &mut TestAppContext) {
    let mut env = env(
        cx,
        &[
            (
                "site.link.toml",
                "url = \"https://example.com/page\"\ntitle = \"Site\"\nkind = \"link\"\n",
            ),
            ("plan.md", "# Plan\n"),
            (".plan.md.notion.toml", "x = 1\n"),
        ],
    )
    .await;
    let (scope, link) = (scope(&mut env), entry(&env, "notes/site.link.toml"));

    run(&mut env, &scope, &link, delete);
    answer(&mut env, "yes");

    until(&mut env, "the record to go", |env| {
        !notes(env).join("site.link.toml").exists()
    })
    .await;
    assert!(notes(&env).join("plan.md").exists());
    assert!(notes(&env).join(".plan.md.notion.toml").exists());
    assert!(!notes(&env).join(".trash").exists());
}

#[gpui::test]
async fn a_refused_manifest_write_aborts_rename_file_with_the_file_untouched(
    cx: &mut TestAppContext,
) {
    let mut env = env(
        cx,
        &[
            ("plan.md", "# Plan\n"),
            (".plan.md.notion.toml", "x = 1\n"),
            ("task:artifacts.toml", "this is [not toml"),
        ],
    )
    .await;
    let (scope, note) = (scope(&mut env), entry(&env, "notes/plan.md"));

    run(&mut env, &scope, &note, rename_note_file);
    answer(&mut env, "Roadmap");

    until(&mut env, "the refusal", |env| echoed(env).is_some()).await;
    assert_eq!(read(&notes(&env).join("plan.md")), "# Plan\n");
    assert!(notes(&env).join(".plan.md.notion.toml").exists());
    assert!(!notes(&env).join("roadmap.md").exists());
}

#[gpui::test]
async fn the_rename_action_runs_outside_the_workspace_update(cx: &mut TestAppContext) {
    let mut env = env(cx, &[("plan.md", "# Plan\n\nThe body.\n")]).await;
    let path = notes(&env).join("plan.md");
    let _editor = open_note(&mut env, &path).await;

    env.workspace.update(&mut env.cx, |workspace, _| {
        crate::actions::register(workspace)
    });
    env.cx.run_until_parked();
    env.cx.dispatch_action(crate::actions::notes::Rename);
    env.cx.run_until_parked();

    let said = echoed(&mut env);
    assert_eq!(prompt(&mut env).as_deref(), Some(TITLE_PROMPT), "{said:?}");
}

/// Opens `plan.md`, registers the actions and dispatches `action` on the active note.
async fn dispatch_on_open_plan(env: &mut Env, action: impl gpui::Action) {
    let path = notes(env).join("plan.md");
    let _editor = open_note(env, &path).await;
    env.workspace.update(&mut env.cx, |workspace, _| {
        crate::actions::register(workspace)
    });
    env.cx.run_until_parked();
    env.cx.dispatch_action(action);
    env.cx.run_until_parked();
}

#[gpui::test]
async fn the_delete_action_runs_outside_the_workspace_update(cx: &mut TestAppContext) {
    let mut env = env(cx, &[("plan.md", "# Plan\n")]).await;
    dispatch_on_open_plan(&mut env, crate::actions::notes::Delete).await;
    let said = echoed(&mut env);
    assert_eq!(prompt(&mut env), Some(delete_prompt("Plan")), "{said:?}");
}

#[gpui::test]
async fn the_rename_file_action_runs_outside_the_workspace_update(cx: &mut TestAppContext) {
    let mut env = env(cx, &[("plan.md", "# Plan\n")]).await;
    dispatch_on_open_plan(&mut env, crate::actions::notes::RenameFile).await;
    let said = echoed(&mut env);
    assert!(prompt(&mut env).is_some(), "{said:?}");
}

#[gpui::test]
async fn the_set_default_action_runs_outside_the_workspace_update(cx: &mut TestAppContext) {
    let mut env = env(
        cx,
        &[
            ("task.md", "# Task\n"),
            ("plan.md", "# Plan\n"),
            (".notes.toml", "default = \"task.md\"\n"),
        ],
    )
    .await;
    dispatch_on_open_plan(&mut env, crate::actions::notes::SetDefault).await;
    let plan = notes(&env).join("plan.md");
    let leaf = env.leaf.clone();
    until(&mut env, "the default to change", move |_| {
        bongos_work_model::notes::default_note(&leaf).is_some_and(|path| path == plan)
    })
    .await;
}
