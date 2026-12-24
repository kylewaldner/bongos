use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use bongos_project_repo::{Git, GitError};
use bongos_setup_model::{
    Marker, MarkerRead, MarkerState, SetupAnswers, marker_path, read_marker, write_marker,
};
use db::AppDatabase;
use gpui::{BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use project::Project;
use settings::SettingsStore;
use tempfile::TempDir;
use workspace::{AppState, MultiWorkspace, SaveIntent, Workspace};

use crate::actions::LastToast;
use crate::apply::{ApplyEnv, current_keymap, current_style};
use crate::flow::SetupFlowView;
use crate::startup::{
    FirstRun, StartupDirs, detect_then_ensure, first_run_flow_closed, first_run_flow_open,
    gate_from_defaults, gate_from_text, register, set_first_run,
};

fn git_never_run() -> Result<Git, GitError> {
    Ok(Git::at(PathBuf::from("/git-is-never-run-by-these-tests")))
}

/// A unique temporary directory, as its canonical path.
fn temp_root() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    (dir, root)
}

/// The startup paths of a home under `root`, none of which exists yet.
fn dirs_in(root: &Path) -> StartupDirs {
    let config = root.join("config");
    let state_dir = root.join("state");
    StartupDirs {
        settings_file: config.join("settings.json"),
        global_settings_file: config.join("global_settings.json"),
        keymap_file: config.join("keymap.json"),
        bongos_dir: root.join("home").join(".bongos"),
        repositories_record: state_dir.join("project_locations.toml"),
        state_dir,
    }
}

fn marker_state(dirs: &StartupDirs) -> Option<MarkerState> {
    match read_marker(&dirs.state_dir) {
        MarkerRead::Valid(marker) => Some(marker.state()),
        _ => None,
    }
}

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "{}").unwrap();
}

/// A once flag of its own for each test, standing for one process.
fn fresh_once_flag() -> &'static AtomicBool {
    Box::leak(Box::new(AtomicBool::new(false)))
}

#[test]
fn each_existing_input_gives_no_flow_and_writes_done() {
    let inputs: [(&str, fn(&mut StartupDirs, &Path)); 7] = [
        ("settings file", |dirs, _| touch(&dirs.settings_file)),
        ("global settings file", |dirs, _| {
            touch(&dirs.global_settings_file)
        }),
        ("keymap file", |dirs, _| touch(&dirs.keymap_file)),
        ("work tree", |dirs, _| {
            std::fs::create_dir_all(&dirs.bongos_dir).unwrap()
        }),
        ("active profile", |dirs, _| {
            touch(&dirs.state_dir.join("active-profile.json"))
        }),
        ("repository record", |dirs, _| {
            touch(&dirs.repositories_record)
        }),
        // A path that cannot be checked (its parent is a file) counts as existing.
        ("unreadable settings path", |dirs, root| {
            touch(&root.join("a-file"));
            dirs.settings_file = root.join("a-file").join("settings.json");
        }),
    ];
    for (name, make) in inputs {
        let (_dir, root) = temp_root();
        let mut dirs = dirs_in(&root);
        make(&mut dirs, &root);
        let ensured = Cell::new(false);
        let first_run = detect_then_ensure(&dirs, true, || ensured.set(true));
        assert_eq!(first_run, FirstRun::SetUpExisting, "{name}");
        assert!(ensured.get(), "{name}: ensure ran");
        assert_eq!(marker_state(&dirs), Some(MarkerState::Done), "{name}");
    }
}

#[test]
fn main_never_calls_ensure_config_files_directly() {
    let main = include_str!("../../bongos/src/main.rs");
    let name = "ensure_config_files";
    let mentions: Vec<usize> = main.match_indices(name).map(|(at, _)| at).collect();
    assert!(!mentions.is_empty(), "main.rs passes {name} to startup");
    for at in mentions {
        let after = main[at + name.len()..].trim_start();
        assert!(
            !after.starts_with('('),
            "main.rs calls {name} directly; pass it to detect_then_ensure instead"
        );
    }
    assert!(
        main.contains("detect_then_ensure("),
        "main.rs decides first-run setup before writing config files"
    );
}

#[test]
fn a_pending_marker_with_existing_files_still_shows_the_flow() {
    // A crash after `pending` and before Finish, by a start that already wrote config files.
    let (_dir, root) = temp_root();
    let dirs = dirs_in(&root);
    write_marker(&dirs.state_dir, &Marker::pending()).unwrap();
    touch(&dirs.settings_file);
    touch(&dirs.keymap_file);
    std::fs::create_dir_all(&dirs.bongos_dir).unwrap();

    let first_run = detect_then_ensure(&dirs, true, || {});
    assert_eq!(first_run, FirstRun::Show);
    assert_eq!(marker_state(&dirs), Some(MarkerState::Pending));
}

#[test]
fn gate_false_writes_nothing() {
    let (_dir, root) = temp_root();
    let dirs = dirs_in(&root);
    let ensured = Cell::new(false);
    let first_run = detect_then_ensure(&dirs, false, || ensured.set(true));
    assert_eq!(first_run, FirstRun::SetUp);
    assert!(ensured.get());
    assert!(!dirs.state_dir.exists(), "no marker and no state dir");

    // The gate is the embedded default, which is on.
    assert!(gate_from_defaults());
    assert!(!gate_from_text("{ \"setup\": { \"enabled\": false } }"));
    assert!(gate_from_text(
        "{\n  // on\n  \"setup\": { \"enabled\": true, },\n}"
    ));
    assert!(!gate_from_text("{ \"setup\": {} }"));
    assert!(!gate_from_text("not json"));
}

#[test]
fn an_unreadable_marker_counts_as_done_and_is_not_rewritten() {
    let (_dir, root) = temp_root();
    let dirs = dirs_in(&root);
    std::fs::create_dir_all(&dirs.state_dir).unwrap();
    let marker = marker_path(&dirs.state_dir);
    std::fs::write(&marker, "{ not a marker").unwrap();

    let first_run = detect_then_ensure(&dirs, true, || {});
    assert_eq!(first_run, FirstRun::SetUp);
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "{ not a marker");
}

#[test]
fn a_failed_pending_write_still_shows_the_flow() {
    let (_dir, root) = temp_root();
    let dirs = dirs_in(&root);
    // A directory where the marker's temporary file goes makes the write fail.
    let temp_file = dirs.state_dir.join(format!(
        "{}.{}.tmp",
        bongos_setup_model::MARKER_FILE_NAME,
        std::process::id()
    ));
    std::fs::create_dir_all(&temp_file).unwrap();

    let ensured = Cell::new(false);
    let first_run = detect_then_ensure(&dirs, true, || ensured.set(true));
    assert_eq!(first_run, FirstRun::Show);
    assert!(ensured.get());
    assert_eq!(read_marker(&dirs.state_dir), MarkerRead::Missing);
}

struct Startup {
    env: ApplyEnv,
    _dir: TempDir,
}

/// An app with setup on, the setup actions, and the startup hook with its own once flag. No
/// workspace exists yet; `first_run` is recorded when given.
fn start(
    first_run: Option<FirstRun>,
    root_dir: (TempDir, PathBuf),
    cx: &mut TestAppContext,
) -> (Startup, std::sync::Arc<AppState>) {
    let (dir, env_root) = root_dir;
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        cx.update_global(|store: &mut SettingsStore, cx| {
            store.update_default_settings(cx, |content| {
                content.project_repository.get_or_insert_default().enabled = Some(false);
                content.setup.get_or_insert_default().enabled = Some(true);
            });
        });
        cx.set_global(AppDatabase::test_new());
        crate::init(cx);
        if let Some(first_run) = first_run {
            set_first_run(first_run, cx);
        }
        app_state
    });
    let env = ApplyEnv {
        fs: app_state.fs.clone(),
        state_dir: env_root.join("state"),
        work_root: env_root.join("work"),
        locations_path: env_root.join("locations.toml"),
        home: env_root.join("home"),
        find_git: git_never_run,
    };
    let hook_env = env.clone();
    cx.update(|cx| register(fresh_once_flag(), Some(hook_env), cx));
    (Startup { env, _dir: dir }, app_state)
}

/// A new window with a workspace, as every launch arm makes.
async fn open_window<'a>(
    app_state: &AppState,
    cx: &'a mut TestAppContext,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    cx.run_until_parked();
    (workspace, cx)
}

fn flow_in(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Option<Entity<SetupFlowView>> {
    workspace.read_with(cx, |workspace, cx| {
        workspace.items_of_type::<SetupFlowView>(cx).next()
    })
}

#[gpui::test]
async fn a_fresh_home_writes_pending_before_ensure_and_opens_the_flow(cx: &mut TestAppContext) {
    let (dir, root) = temp_root();
    let dirs = dirs_in(&root);
    let first_run = detect_then_ensure(&dirs, true, || {
        assert_eq!(
            marker_state(&dirs),
            Some(MarkerState::Pending),
            "pending is on disk before the config files are written"
        );
        touch(&dirs.settings_file);
        touch(&dirs.keymap_file);
    });
    assert_eq!(first_run, FirstRun::Show, "no state dir and no home files");

    let (_startup, app_state) = start(Some(first_run), (dir, root), cx);
    assert!(
        cx.update(|cx| first_run_flow_open(cx)),
        "the flow is about to open"
    );
    let (workspace, cx) = open_window(&app_state, cx).await;
    let view = flow_in(&workspace, cx).expect("the flow opened");
    assert!(cx.update(|_, cx| first_run_flow_open(cx)));

    let id = view.entity_id();
    drop(view);
    workspace.update_in(cx, |workspace, window, cx| {
        let pane = workspace
            .pane_for_item_id(id)
            .expect("the tab is in a pane");
        pane.update(cx, |pane, cx| {
            pane.close_item_by_id(id, SaveIntent::Close, window, cx)
        })
        .detach();
    });
    cx.run_until_parked();
    assert!(!cx.update(|_, cx| first_run_flow_open(cx)));
    assert_eq!(marker_state(&dirs), Some(MarkerState::Done));
}

#[gpui::test]
async fn a_question_for_the_first_window_waits_until_the_flow_closes(cx: &mut TestAppContext) {
    let (dir, root) = temp_root();
    let dirs = dirs_in(&root);
    let first_run = detect_then_ensure(&dirs, true, || {});
    let (_startup, app_state) = start(Some(first_run), (dir, root), cx);

    // Asked before the window exists: the flow is about to open, so the wait is pending.
    let mut closed = cx.update(|cx| first_run_flow_closed(cx));
    let (workspace, cx) = open_window(&app_state, cx).await;
    assert!(
        closed.try_recv().unwrap().is_none(),
        "no answer while the flow is about to open or open"
    );
    let view = flow_in(&workspace, cx).expect("the flow opened");
    let mut later = cx.update(|_, cx| first_run_flow_closed(cx));
    assert!(later.try_recv().unwrap().is_none(), "the flow is open");

    let id = view.entity_id();
    drop(view);
    workspace.update_in(cx, |workspace, window, cx| {
        let pane = workspace
            .pane_for_item_id(id)
            .expect("the tab is in a pane");
        pane.update(cx, |pane, cx| {
            pane.close_item_by_id(id, SaveIntent::Close, window, cx)
        })
        .detach();
    });
    cx.run_until_parked();
    assert_eq!(
        closed.try_recv().unwrap(),
        Some(()),
        "released by the close"
    );
    assert_eq!(later.try_recv().unwrap(), Some(()), "released by the close");

    let mut after = cx.update(|_, cx| first_run_flow_closed(cx));
    assert_eq!(after.try_recv().unwrap(), Some(()), "nothing to wait for");
}

#[gpui::test]
async fn an_applying_marker_resumes(cx: &mut TestAppContext) {
    let (dir, root) = temp_root();
    let dirs = dirs_in(&root);
    let (startup, app_state) = start(None, (dir, root), cx);
    let answers = cx.update(|cx| SetupAnswers {
        keymap: current_keymap(cx),
        prompt_style: current_style(cx),
        repositories: Vec::new(),
    });
    write_marker(&dirs.state_dir, &Marker::applying(answers.clone())).unwrap();
    touch(&dirs.settings_file);

    let first_run = detect_then_ensure(&dirs, true, || {});
    assert_eq!(first_run, FirstRun::Resume(answers));
    cx.update(|cx| set_first_run(first_run, cx));

    let (workspace, cx) = open_window(&app_state, cx).await;
    assert!(flow_in(&workspace, cx).is_none(), "a resume opens no flow");
    assert_eq!(
        read_marker(&startup.env.state_dir),
        MarkerRead::Valid(Marker::done())
    );
    let toast = cx.update(|_, cx| cx.try_global::<LastToast>().map(|toast| toast.0.clone()));
    assert_eq!(
        toast.as_deref(),
        Some("Setup finished: 0 written, 0 already there")
    );
    assert!(!cx.update(|_, cx| first_run_flow_open(cx)));
}

#[gpui::test]
async fn done_or_no_first_run_does_nothing(cx: &mut TestAppContext) {
    let (dir, root) = temp_root();
    let dirs = dirs_in(&root);
    write_marker(&dirs.state_dir, &Marker::done()).unwrap();
    let first_run = detect_then_ensure(&dirs, true, || {});
    assert_eq!(first_run, FirstRun::SetUp);

    // No `FirstRun` recorded counts as set up.
    let (startup, app_state) = start(None, (dir, root), cx);
    assert!(!cx.update(|cx| first_run_flow_open(cx)));
    let (workspace, cx) = open_window(&app_state, cx).await;
    assert!(flow_in(&workspace, cx).is_none());
    assert_eq!(
        read_marker(&startup.env.state_dir),
        MarkerRead::Valid(Marker::done())
    );
    assert!(cx.update(|_, cx| cx.try_global::<LastToast>().is_none()));
}

#[gpui::test]
async fn a_recorded_set_up_does_nothing(cx: &mut TestAppContext) {
    let (_startup, app_state) = start(Some(FirstRun::SetUp), temp_root(), cx);
    let (workspace, cx) = open_window(&app_state, cx).await;
    assert!(flow_in(&workspace, cx).is_none());
    assert!(cx.update(|_, cx| cx.try_global::<LastToast>().is_none()));
}

#[gpui::test]
async fn open_files_shows_it_once(cx: &mut TestAppContext) {
    let (_startup, app_state) = start(Some(FirstRun::Show), temp_root(), cx);
    let (first, first_cx) = open_window(&app_state, cx).await;
    assert!(
        flow_in(&first, first_cx).is_some(),
        "the first window shows it"
    );

    // Opening files or a second window in the same process makes more workspaces.
    let (second, second_cx) = open_window(&app_state, cx).await;
    assert!(
        flow_in(&second, second_cx).is_none(),
        "a second window does not"
    );
    let (third, third_cx) = open_window(&app_state, cx).await;
    assert!(flow_in(&third, third_cx).is_none(), "nor does a reopen");
}
