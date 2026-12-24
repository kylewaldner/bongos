use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_project_repo::{Git, GitError};
use bongos_setup_model::{
    KeymapChoice, Marker, MarkerRead, MarkerState, PromptStyleChoice, RepositoryHealth,
    SetupAnswers, read_marker, write_marker,
};
use bongos_work::WorkPanel;
use db::AppDatabase;
use fs::Fs;
use gpui::{BorrowAppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use project::Project;
use settings::{BaseKeymapContent, MinibufferStyleContent, SettingsStore};
use tempfile::TempDir;
use workspace::{AppState, MultiWorkspace, SaveIntent, Workspace};

use crate::apply::ApplyEnv;
use crate::controls::ChoiceValue;
use crate::flow::{ApplyStarts, FlowState, ListedRepository, Page, SetupFlowView, show_with_env};

/// Git is never run by these tests: they use old-format projects, which need no git process.
fn git_never_run() -> Result<Git, GitError> {
    Ok(Git::at(PathBuf::from("/git-is-never-run-by-these-tests")))
}

/// A unique temporary directory, as its canonical path.
fn temp_root() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    (dir, root)
}

/// A git repository folder `name` under `root`.
fn git_repository(root: &Path, name: &str) -> PathBuf {
    let path = root.join("code").join(name);
    std::fs::create_dir_all(path.join(".git")).unwrap();
    std::fs::canonicalize(path).unwrap()
}

/// A folder `name` under `root` that is not a git repository.
fn plain_folder(root: &Path, name: &str) -> PathBuf {
    let path = root.join("code").join(name);
    std::fs::create_dir_all(&path).unwrap();
    std::fs::canonicalize(path).unwrap()
}

fn fresh_state(home: &Path) -> FlowState {
    FlowState::new(
        KeymapChoice::Emacs,
        PromptStyleChoice::Modal,
        Vec::new(),
        home.to_path_buf(),
    )
}

fn text_of(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn pages_come_in_order_with_step_text() {
    let (_dir, root) = temp_root();
    let mut state = fresh_state(&root);
    let mut seen = Vec::new();
    loop {
        seen.push((state.page(), state.page().title(), state.page().step_text()));
        let before = state.page();
        state.next();
        if state.page() == before {
            break;
        }
    }
    assert_eq!(
        seen,
        vec![
            (Page::Keymap, "Keybinding mode", Some("Step 1 of 3")),
            (Page::PromptStyle, "Prompt style", Some("Step 2 of 3")),
            (Page::Repositories, "Repositories", Some("Step 3 of 3")),
            (Page::Summary, "Summary", None),
        ]
    );
    assert_eq!(Page::ALL.map(|page| page.title()).len(), 4);
}

#[test]
fn skip_on_each_page_gives_the_defaults() {
    let (_dir, root) = temp_root();
    let repository = git_repository(&root, "alpha");
    let mut state = fresh_state(&root);

    // A page's answer is dropped by Skip, whatever was chosen on it.
    state.choose(ChoiceValue::Keymap(KeymapChoice::Vim));
    state.skip();
    assert_eq!(state.page(), Page::PromptStyle);
    state.choose(ChoiceValue::PromptStyle(PromptStyleChoice::Minibuffer));
    state.skip();
    assert_eq!(state.page(), Page::Repositories);
    state.add_path(text_of(&repository)).unwrap();
    assert_eq!(state.picks().len(), 1);
    state.skip();
    assert_eq!(state.page(), Page::Summary);
    assert!(state.picks().is_empty());
    assert_eq!(state.answers(), SetupAnswers::defaults());
    assert_eq!(state.skip_answers(), SetupAnswers::defaults());

    // Skip on a rerun takes the current values, not the defaults.
    let mut rerun = FlowState::new(
        KeymapChoice::Vim,
        PromptStyleChoice::Minibuffer,
        Vec::new(),
        root,
    );
    rerun.choose(ChoiceValue::Keymap(KeymapChoice::VsCode));
    rerun.skip();
    rerun.skip();
    rerun.skip();
    assert_eq!(rerun.page(), Page::Summary);
    assert_eq!(rerun.keymap(), KeymapChoice::Vim);
    assert_eq!(rerun.prompt_style(), PromptStyleChoice::Minibuffer);
}

#[test]
fn back_keeps_an_answer() {
    let (_dir, root) = temp_root();
    let repository = git_repository(&root, "alpha");
    let mut state = fresh_state(&root);
    state.back();
    assert_eq!(
        state.page(),
        Page::Keymap,
        "there is nothing before the first page"
    );

    state.choose(ChoiceValue::Keymap(KeymapChoice::VsCode));
    state.next();
    state.choose(ChoiceValue::PromptStyle(PromptStyleChoice::Minibuffer));
    state.next();
    state.add_path(text_of(&repository)).unwrap();
    state.next();
    assert_eq!(state.page(), Page::Summary);

    state.back();
    state.back();
    state.back();
    assert_eq!(state.page(), Page::Keymap);
    assert_eq!(state.keymap(), KeymapChoice::VsCode);
    assert!(
        state
            .keymap_rows()
            .iter()
            .any(|row| row.selected && row.value == ChoiceValue::Keymap(KeymapChoice::VsCode))
    );
    assert_eq!(state.prompt_style(), PromptStyleChoice::Minibuffer);
    assert_eq!(state.picks().len(), 1);
    let answers = state.answers();
    assert_eq!(answers.keymap, KeymapChoice::VsCode);
    assert_eq!(answers.repositories.len(), 1);
    assert_eq!(answers.repositories[0].path, repository);
}

#[test]
fn a_refused_pick_shows_its_message_and_adds_nothing() {
    let (_dir, root) = temp_root();
    let home = root.join("home");
    let listed = git_repository(&root, "listed");
    let picked = git_repository(&root, "picked");
    let plain = plain_folder(&root, "plain");
    let mut state = FlowState::new(
        KeymapChoice::Emacs,
        PromptStyleChoice::Modal,
        vec![ListedRepository::new("work-repo", text_of(&listed), &home)],
        home.clone(),
    );

    let message = state.add_path(text_of(&plain)).unwrap_err();
    assert!(message.contains("Not a git repository"), "{message}");
    assert!(message.contains(text_of(&plain)), "{message}");
    assert_eq!(state.refusal(), Some(message.as_str()));
    assert!(state.picks().is_empty());

    let message = state
        .add_path(text_of(&root.join("code").join("nowhere")))
        .unwrap_err();
    assert!(message.contains("Folder not found"), "{message}");
    assert!(state.picks().is_empty());
    assert!(state.add_path("   ").is_err());
    assert!(state.picks().is_empty());

    // A folder the settings already list.
    let message = state.add_path(text_of(&listed)).unwrap_err();
    assert!(message.contains("Already listed as work-repo"), "{message}");
    assert_eq!(state.refusal(), Some(message.as_str()));
    assert!(state.picks().is_empty());

    // A folder picked before, even written another way.
    state.add_path(text_of(&picked)).unwrap();
    assert_eq!(state.refusal(), None, "a good pick clears the message");
    assert_eq!(state.picks().len(), 1);
    let again = format!("{}/../picked/", text_of(&picked));
    let message = state.add_path(&again).unwrap_err();
    assert!(message.contains("Already picked as picked"), "{message}");
    assert_eq!(state.picks().len(), 1);

    // Going on to another page drops the message.
    state.next();
    assert_eq!(state.refusal(), None);
}

fn use_settings(text: &str, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.update_global(|store: &mut SettingsStore, cx| {
            store.set_user_settings(text, cx).result().unwrap();
        })
    });
}

struct Flow {
    workspace: Entity<Workspace>,
    fs: Arc<dyn Fs>,
    env: ApplyEnv,
    root: PathBuf,
    _dir: TempDir,
}

/// A workspace with the setup actions, a settings store on the defaults, a fake file system for
/// the settings file and a unique temporary directory for the marker and the work root.
async fn flow_window(cx: &mut TestAppContext) -> (Flow, &mut VisualTestContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        cx.update_global(|store: &mut SettingsStore, cx| {
            // Old-format projects, which need no git process.
            store.update_default_settings(cx, |content| {
                content.project_repository.get_or_insert_default().enabled = Some(false);
            });
        });
        cx.set_global(AppDatabase::test_new());
        crate::init(cx);
        bongos_buffers_core::init(cx);
        bongos_window::init(cx);
        bongos_buffers::init(cx);
        app_state
    });
    let (dir, root) = temp_root();
    let env = ApplyEnv {
        fs: app_state.fs.clone(),
        state_dir: root.join("state"),
        work_root: root.join("work"),
        locations_path: root.join("locations.toml"),
        home: root.join("home"),
        find_git: git_never_run,
    };
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    workspace.update_in(cx, |workspace, window, cx| {
        crate::actions::register(workspace);
        bongos_work::init_surface(workspace, window, cx);
        window.focus(&gpui::Focusable::focus_handle(workspace, cx), cx)
    });
    cx.run_until_parked();
    let flow = Flow {
        workspace,
        fs: app_state.fs.clone(),
        env,
        root,
        _dir: dir,
    };
    (flow, cx)
}

impl Flow {
    fn show(&self, cx: &mut VisualTestContext) -> Entity<SetupFlowView> {
        let env = self.env.clone();
        self.workspace.update_in(cx, |workspace, window, cx| {
            show_with_env(workspace, env, window, cx)
        });
        cx.run_until_parked();
        self.view(cx).expect("the flow is open")
    }

    fn view(&self, cx: &mut VisualTestContext) -> Option<Entity<SetupFlowView>> {
        self.workspace.read_with(cx, |workspace, cx| {
            workspace.items_of_type::<SetupFlowView>(cx).next()
        })
    }

    fn marker_state(&self) -> Option<MarkerState> {
        match read_marker(&self.env.state_dir) {
            MarkerRead::Valid(marker) => Some(marker.state()),
            _ => None,
        }
    }

    fn starts(&self, cx: &mut VisualTestContext) -> usize {
        cx.update(|_, cx| cx.try_global::<ApplyStarts>().map_or(0, |starts| starts.0))
    }

    async fn settings(&self) -> Option<settings::SettingsContent> {
        let text = self.fs.load(paths::settings_file()).await.ok()?;
        let content: settings::UserSettingsContent =
            settings::parse_json_with_comments(&text).unwrap();
        Some(*content.content)
    }
}

#[gpui::test]
async fn a_rerun_preselects_the_current_values_and_lists_the_repositories(cx: &mut TestAppContext) {
    let (flow, cx) = flow_window(cx).await;
    let repository = git_repository(&flow.root, "alpha");
    let missing = flow.root.join("code").join("gone");
    use_settings(
        &serde_json::json!({
            "setup": { "enabled": true },
            "base_keymap": "vim",
            "minibuffer": { "style": "minibuffer" },
            "work": { "repositories": [
                { "name": "alpha", "path": text_of(&repository) },
                { "name": "gone", "path": text_of(&missing) },
            ] },
        })
        .to_string(),
        cx,
    );

    let action = cx.update(|_, cx| cx.build_action("setup::RunFirstRunSetup", None).unwrap());
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
    let view = flow.view(cx).expect("the action opened the flow");
    let active = flow.workspace.read_with(cx, |workspace, cx| {
        workspace.active_item_as::<SetupFlowView>(cx)
    });
    assert_eq!(active, Some(view.clone()), "the flow is the active tab");

    view.read_with(cx, |view, _| {
        let state = view.state();
        assert_eq!(state.page(), Page::Keymap);
        assert_eq!(state.keymap(), KeymapChoice::Vim);
        assert_eq!(state.prompt_style(), PromptStyleChoice::Minibuffer);
        assert!(
            state
                .keymap_rows()
                .iter()
                .any(|row| row.selected && row.value == ChoiceValue::Keymap(KeymapChoice::Vim))
        );
        assert!(state.prompt_style_rows().iter().any(|row| row.selected
            && row.value == ChoiceValue::PromptStyle(PromptStyleChoice::Minibuffer)));
        let listed: Vec<_> = state
            .listed()
            .iter()
            .map(|row| (row.name.as_str(), row.health.clone()))
            .collect();
        assert_eq!(
            listed,
            vec![
                ("alpha", RepositoryHealth::Ok),
                ("gone", RepositoryHealth::FolderNotFound)
            ]
        );
        assert!(state.picks().is_empty());
        assert_eq!(state.skip_answers().keymap, KeymapChoice::Vim);
    });

    // Running it again shows the tab that is open.
    cx.update(|window, cx| {
        let action = cx.build_action("setup::RunFirstRunSetup", None).unwrap();
        window.dispatch_action(action, cx)
    });
    cx.run_until_parked();
    let count = flow.workspace.read_with(cx, |workspace, cx| {
        workspace.items_of_type::<SetupFlowView>(cx).count()
    });
    assert_eq!(count, 1);
}

#[gpui::test]
async fn finish_writes_through_apply_closes_the_item_and_focuses_the_work_panel(
    cx: &mut TestAppContext,
) {
    let (flow, cx) = flow_window(cx).await;
    let repository = git_repository(&flow.root, "alpha");
    let view = flow.show(cx);
    assert!(flow.settings().await.is_none());

    view.update(cx, |view, cx| {
        view.choose(ChoiceValue::Keymap(KeymapChoice::Vim), cx);
        view.choose(ChoiceValue::PromptStyle(PromptStyleChoice::Minibuffer), cx);
        view.add_path(text_of(&repository), cx);
    });
    cx.run_until_parked();
    assert!(
        flow.settings().await.is_none(),
        "nothing is written before Finish"
    );
    assert_eq!(flow.marker_state(), None);

    view.update_in(cx, |view, window, cx| view.finish(window, cx));
    cx.run_until_parked();

    let settings = flow.settings().await.expect("Finish wrote the settings");
    assert_eq!(settings.base_keymap, Some(BaseKeymapContent::Vim));
    assert_eq!(
        settings.minibuffer.and_then(|minibuffer| minibuffer.style),
        Some(MinibufferStyleContent::Minibuffer)
    );
    let entries: Vec<_> = settings
        .work
        .and_then(|work| work.repositories)
        .unwrap_or_default()
        .into_iter()
        .map(|entry| (entry.name, entry.path))
        .collect();
    assert_eq!(
        entries,
        vec![("alpha".to_string(), text_of(&repository).to_string())]
    );
    assert_eq!(flow.marker_state(), Some(MarkerState::Done));
    assert!(flow.view(cx).is_none(), "Finish closed the tab");
    assert_eq!(flow.starts(cx), 1, "the apply ran once");

    let focused = flow.workspace.update_in(cx, |workspace, window, cx| {
        let panel = workspace::buffers::surface::<WorkPanel>(workspace, cx).expect("the Work view");
        panel.focus_handle(cx).contains_focused(window, cx)
    });
    assert!(focused, "the Work panel has focus");
}

#[gpui::test]
async fn closing_the_tab_marks_setup_done_once(cx: &mut TestAppContext) {
    let (flow, cx) = flow_window(cx).await;
    let view = flow.show(cx);
    assert_eq!(flow.marker_state(), None);
    view.update(cx, |view, cx| {
        // An answer given but never finished is not applied.
        view.choose(ChoiceValue::Keymap(KeymapChoice::Vim), cx);
    });

    let id = view.entity_id();
    flow.workspace.update_in(cx, |workspace, window, cx| {
        let pane = workspace
            .pane_for_item_id(id)
            .expect("the tab is in a pane");
        pane.update(cx, |pane, cx| {
            pane.close_item_by_id(id, SaveIntent::Close, window, cx)
        })
        .detach();
    });
    cx.run_until_parked();

    assert!(flow.view(cx).is_none());
    assert_eq!(flow.marker_state(), Some(MarkerState::Done));
    assert!(
        flow.settings().await.is_none(),
        "closing the tab applies the preselections, which write nothing"
    );
    assert_eq!(flow.starts(cx), 1);

    // The marker is the only thing that says a fresh user is not asked again.
    write_marker(&flow.env.state_dir, &Marker::pending()).unwrap();
    cx.run_until_parked();
    assert_eq!(flow.marker_state(), Some(MarkerState::Pending));
    assert_eq!(flow.starts(cx), 1);
}

#[gpui::test]
async fn the_summary_names_the_settings_file_and_the_marker(cx: &mut TestAppContext) {
    let (flow, cx) = flow_window(cx).await;
    let repository = git_repository(&flow.root, "alpha");
    let view = flow.show(cx);
    view.update(cx, |view, cx| {
        view.choose(ChoiceValue::Keymap(KeymapChoice::VsCode), cx);
        view.add_path(text_of(&repository), cx);
        view.go_next(cx);
        view.go_next(cx);
        view.go_next(cx);
    });

    let summary = view.read_with(cx, |view, _| {
        assert_eq!(view.state().page(), Page::Summary);
        view.summary()
    });
    let marker = bongos_setup_model::marker_path(&flow.env.state_dir);
    assert_eq!(
        summary.saved_to,
        format!("Saved to {}", paths::settings_file().display())
    );
    assert_eq!(
        summary.setup_state,
        format!("Setup state: {}", marker.display())
    );
    assert_eq!(
        summary.answers[..2],
        [
            "Keybinding mode: VS Code".to_string(),
            "Prompt style: Modal dialog".to_string()
        ]
    );
    assert!(
        summary
            .answers
            .iter()
            .any(|line| line.contains(text_of(&repository)))
    );
}
