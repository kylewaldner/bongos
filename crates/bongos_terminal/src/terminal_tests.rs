//! Tests of where the `terminal: open` commands start and of the home terminal's buffer, over
//! display-only terminals.

use std::path::{Path, PathBuf};

use bongos_buffers_core::live::{self, LiveBuffers};
use bongos_work::Repository;
use bongos_work_model::store::{WorkTree, load};
use gpui::{TestAppContext, VisualTestContext};
use project::Project;
use settings::WorkRepositoryContent;
use tempfile::TempDir;
use terminal_view::terminals;
use workspace::{AppState, MultiWorkspace};

use crate::{
    NO_WORKTREE, Placement, open_at_home, resolve_directory_input, resolve_home_directory,
    resolve_open_directory, resolve_worktree,
};

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("a file path has a parent"))
        .expect("the directory is created");
    std::fs::write(path, text).expect("the file is written");
}

fn task_toml(id: &str, goal: &str, extra: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"pr-ship\"\nstatus = \"open\"\n\
         created = 2020-01-01T10:00:00Z\n{extra}"
    )
}

/// A project listing the repository `app`, with the leaf `t1` (a worktree that exists), the leaf
/// `t2` (none) and the leaf `t3` (a recorded worktree that is gone).
fn seed(base: &Path) -> (WorkTree, Vec<Repository>) {
    let root = base.join("work");
    let project = root.join("projects/invoicing");
    write(
        &project.join("project.toml"),
        "schema = 1\ntitle = \"Invoicing\"\nrepositories = [\"app\"]\n",
    );
    write(
        &project.join("task.toml"),
        &task_toml("top", "Invoicing", "").replace("pr-ship", "other"),
    );
    let tasks = project.join("tasks");
    let worktree = base.join("worktrees/spec");
    std::fs::create_dir_all(&worktree).expect("the worktree is created");
    write(
        &tasks.join("spec/task.toml"),
        &task_toml(
            "t1",
            "Spec",
            &format!("worktree = \"{}\"\n", worktree.display()),
        ),
    );
    write(
        &tasks.join("plain/task.toml"),
        &task_toml("t2", "Plain", ""),
    );
    write(
        &tasks.join("gone/task.toml"),
        &task_toml(
            "t3",
            "Gone",
            &format!("worktree = \"{}\"\n", base.join("worktrees/gone").display()),
        ),
    );
    std::fs::create_dir_all(base.join("repos/app")).expect("the repository is created");
    let repository = Repository::from(&WorkRepositoryContent {
        name: "app".to_string(),
        path: base.join("repos/app").to_string_lossy().into_owned(),
        setup_command: None,
        merge_is_ship: None,
        deployments: None,
        branch_template: None,
        worktree_root: None,
    });
    (load(&root), vec![repository])
}

fn base_of(temp: &TempDir) -> PathBuf {
    std::fs::canonicalize(temp.path()).expect("the temporary directory exists")
}

#[test]
fn open_uses_the_primary_repository() {
    let temp = TempDir::new().expect("a temporary directory");
    let base = base_of(&temp);
    let (tree, repositories) = seed(&base);
    let first = Some(base.join("first"));

    let on_task = resolve_open_directory(Some(&tree), Some("t2"), &repositories, first.clone());
    assert_eq!(on_task, Some(base.join("repos/app")));

    let nothing_focused = resolve_open_directory(Some(&tree), None, &repositories, first.clone());
    assert_eq!(
        nothing_focused, first,
        "no focused project: the first directory"
    );
    let work_off = resolve_open_directory(None, Some("t2"), &repositories, first.clone());
    assert_eq!(work_off, first);
}

#[test]
fn open_in_worktree_uses_the_tasks_worktree() {
    let temp = TempDir::new().expect("a temporary directory");
    let base = base_of(&temp);
    let (tree, _) = seed(&base);
    assert_eq!(
        resolve_worktree(&tree, Some("t1")),
        Ok(base.join("worktrees/spec"))
    );
}

#[test]
fn open_in_worktree_reports_none_without_a_focused_worktree() {
    let temp = TempDir::new().expect("a temporary directory");
    let base = base_of(&temp);
    let (tree, _) = seed(&base);
    let none = Err(NO_WORKTREE.to_string());
    assert_eq!(resolve_worktree(&tree, None), none, "no task is focused");
    assert_eq!(resolve_worktree(&tree, Some("t2")), none, "no worktree");
    assert_eq!(
        resolve_worktree(&tree, Some("t3")),
        none,
        "worktree is gone"
    );
    assert_eq!(resolve_worktree(&tree, Some("nope")), none, "unknown task");
}

#[test]
fn open_in_directory_refuses_a_file() {
    let temp = TempDir::new().expect("a temporary directory");
    let base = base_of(&temp);
    let file = base.join("notes.txt");
    write(&file, "text");
    let refused = resolve_directory_input(&file.to_string_lossy());
    assert!(
        refused.is_err_and(|message| message.contains("is not a directory")),
        "a file is refused"
    );
    assert!(resolve_directory_input("").is_err());
    assert_eq!(resolve_directory_input(&base.to_string_lossy()), Ok(base));
}

#[test]
fn open_at_home_prefers_setting_then_shell_environment_then_process_home() {
    let process = Path::new("/process/home");
    assert_eq!(
        resolve_home_directory(Some("/setting/home"), Some("/shell/home"), Some(process)),
        Some(PathBuf::from("/setting/home"))
    );
    assert_eq!(
        resolve_home_directory(None, Some("/shell/home"), Some(process)),
        Some(PathBuf::from("/shell/home"))
    );
    assert_eq!(
        resolve_home_directory(Some(" "), Some(""), Some(process)),
        Some(process.to_path_buf()),
        "blank values count as unset"
    );
    assert_eq!(resolve_home_directory(None, None, None), None);
}

struct World {
    cx: VisualTestContext,
}

async fn setup(cx: &mut TestAppContext) -> World {
    let params = cx.update(|cx| {
        let params = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        bongos_buffers_core::init(cx);
        terminal_view::init(cx);
        terminals::use_display_only_terminals(cx);
        params
    });
    let project = Project::test(params.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    World {
        cx: VisualTestContext::from_window(window.into(), cx),
    }
}

/// Opens the home terminal with `home` as the process's `HOME` and returns its buffer.
fn open_home(world: &mut World, home: &Path) -> bongos_buffers_model::BufferId {
    let home = home.to_path_buf();
    world
        .cx
        .update(|window, cx| open_at_home(Some(home), Placement::Setting, window, cx));
    world.cx.run_until_parked();
    world.cx.update(|_, cx| {
        let rows = live::list(cx);
        let [row] = rows.as_slice() else {
            panic!("one buffer is open, found {}", rows.len());
        };
        assert_eq!(row.kind, "terminal");
        row.id
    })
}

#[gpui::test]
async fn the_home_terminal_has_no_project(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let temp = TempDir::new().expect("a temporary directory");
    let home = base_of(&temp);
    let id = open_home(&mut world, &home);
    world.cx.update(|_, cx| {
        let registry = LiveBuffers::global(cx).expect("the registry is installed");
        assert!(registry.read(cx).project(id).is_none());
        assert_eq!(
            terminals::display_only_shell_directories(cx),
            vec![Some(home.clone())]
        );
    });
}

#[gpui::test]
async fn the_home_terminal_shows_in_the_global_buffer_list(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let temp = TempDir::new().expect("a temporary directory");
    let id = open_home(&mut world, &base_of(&temp));
    world.cx.update(|_, cx| {
        let row = live::list(cx)
            .into_iter()
            .find(|row| row.id == id)
            .expect("the buffer list holds the terminal");
        assert_eq!(row.mode.as_str(), "terminal-mode");
        assert!(!row.shown_in.is_empty(), "it is shown in the active pane");
    });
}
