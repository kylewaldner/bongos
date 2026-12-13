use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_project_repo::{Git, GitError};
use bongos_setup_model::{KeymapChoice, PromptStyleChoice};
use fs::Fs;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, IntoElement as _, ParentElement as _,
    TestAppContext, VisualTestContext, div,
};
use project::Project;
use settings::{BaseKeymapContent, MinibufferStyleContent, SettingsStore, update_settings_file};
use tempfile::TempDir;
use ui::InteractiveElement as _;
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::actions::LastToast;
use crate::apply::ApplyEnv;
use crate::{GeneralSettingsSections, GeneralSettingsView};

fn git_never_run() -> Result<Git, GitError> {
    Ok(Git::at(PathBuf::from("/git-is-never-run-by-these-tests")))
}

struct Page {
    dir: TempDir,
    fs: Arc<dyn Fs>,
    workspace: Entity<Workspace>,
    view: Entity<GeneralSettingsView>,
}

impl Page {
    fn root(&self) -> PathBuf {
        std::fs::canonicalize(self.dir.path()).unwrap()
    }

    /// A git repository folder `name` under `code/`, as its canonical path.
    fn repository(&self, name: &str) -> PathBuf {
        let path = self.root().join("code").join(name);
        std::fs::create_dir_all(path.join(".git")).unwrap();
        std::fs::canonicalize(path).unwrap()
    }

    async fn settings_text(&self) -> String {
        self.fs.load(paths::settings_file()).await.unwrap()
    }

    async fn reset_settings_file(&self, text: &str) {
        self.fs
            .save(paths::settings_file(), &text.into(), Default::default())
            .await
            .unwrap();
    }
}

/// A workspace with the page open on a settings file holding `text`. `make_text` gets the
/// canonical root of the unique temporary directory, so a test can name folders in the text.
async fn open_page(
    make_text: impl FnOnce(&Path) -> String,
    before_open: impl FnOnce(&mut TestAppContext),
    cx: &mut TestAppContext,
) -> (Page, &mut VisualTestContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        command_palette_hooks::init(cx);
        bongos_minibuffer::init(cx);
        app_state
    });
    before_open(cx);
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let text = make_text(&root);
    app_state
        .fs
        .save(
            paths::settings_file(),
            &text.as_str().into(),
            Default::default(),
        )
        .await
        .unwrap();
    cx.update(|cx| {
        cx.update_global(|store: &mut SettingsStore, cx| {
            store.set_user_settings(&text, cx).result().unwrap();
        })
    });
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
    let view = workspace.update_in(cx, |workspace, window, cx| {
        window.focus(&gpui::Focusable::focus_handle(workspace, cx), cx);
        let weak = cx.entity().downgrade();
        let view = cx.new(|cx| GeneralSettingsView::new(weak, env, cx));
        let pane = workspace.active_pane().clone();
        workspace.add_item(pane, Box::new(view.clone()), None, true, true, window, cx);
        view
    });
    cx.run_until_parked();
    let page = Page {
        dir,
        fs: app_state.fs.clone(),
        workspace,
        view,
    };
    (page, cx)
}

fn json(text: &str) -> String {
    serde_json::to_string(text).unwrap()
}

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn last_toast(cx: &mut VisualTestContext) -> String {
    cx.update(|_, cx| cx.global::<LastToast>().0.clone())
}

#[gpui::test]
async fn a_keymap_click_writes_the_bytes_of_set_keybindings(cx: &mut TestAppContext) {
    let initial = "// mine\n{\n  \"buffer_font_size\": 15\n}\n";
    let (page, cx) = open_page(|_| initial.to_string(), |_| {}, cx).await;

    page.view
        .update(cx, |view, cx| view.click_keymap(KeymapChoice::Vim, cx));
    cx.run_until_parked();
    let clicked = page.settings_text().await;
    assert_ne!(clicked, initial);

    // What `settings: set keybindings` does when its choice is confirmed.
    page.reset_settings_file(initial).await;
    let fs = page.fs.clone();
    cx.update(|_, cx| {
        update_settings_file(fs, cx, |settings, _| {
            settings.base_keymap = Some(BaseKeymapContent::Vim);
        })
    });
    cx.run_until_parked();
    assert_eq!(clicked, page.settings_text().await);
}

#[gpui::test]
async fn a_style_click_writes_the_bytes_of_set_style(cx: &mut TestAppContext) {
    let initial = "// mine\n{\n  \"minibuffer\": {\n    \"max_rows\": 9\n  }\n}\n";
    let (page, cx) = open_page(|_| initial.to_string(), |_| {}, cx).await;

    page.view.update(cx, |view, cx| {
        view.click_style(PromptStyleChoice::Minibuffer, cx)
    });
    cx.run_until_parked();
    let clicked = page.settings_text().await;
    assert_ne!(clicked, initial);

    // What `minibuffer: set style` does when its choice is confirmed.
    page.reset_settings_file(initial).await;
    let fs = page.fs.clone();
    cx.update(|_, cx| {
        update_settings_file(fs, cx, |content, _| {
            content.minibuffer.get_or_insert_default().style =
                Some(MinibufferStyleContent::Minibuffer);
        })
    });
    cx.run_until_parked();
    assert_eq!(clicked, page.settings_text().await);
}

#[gpui::test]
async fn an_outside_change_shows_in_the_controls(cx: &mut TestAppContext) {
    let (page, cx) = open_page(|_| "{}".to_string(), |_| {}, cx).await;
    let (keymap, style) = page.view.read_with(cx, |view, _| view.selected());
    let other_keymap = if keymap == KeymapChoice::Vim {
        KeymapChoice::VsCode
    } else {
        KeymapChoice::Vim
    };
    let other_style = if style == PromptStyleChoice::Minibuffer {
        PromptStyleChoice::Modal
    } else {
        PromptStyleChoice::Minibuffer
    };

    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.base_keymap = Some(crate::keymap_to_content(other_keymap));
                content.minibuffer.get_or_insert_default().style =
                    Some(crate::style_to_content(other_style));
            });
        });
    });
    cx.run_until_parked();
    assert_eq!(
        page.view.read_with(cx, |view, _| view.selected()),
        (other_keymap, other_style)
    );
}

fn two_repositories_text(root: &Path) -> String {
    let healthy = root.join("code").join("healthy");
    std::fs::create_dir_all(healthy.join(".git")).unwrap();
    let healthy = std::fs::canonicalize(healthy).unwrap();
    let gone = root.join("code").join("gone");
    format!(
        "{{\n  \"work\": {{\n    \"repositories\": [\n      {{ \"name\": \"healthy\", \"path\": {} }},\n      {{ \"name\": \"gone\", \"path\": {} }}\n    ]\n  }}\n}}\n",
        json(healthy.to_str().unwrap()),
        json(gone.to_str().unwrap()),
    )
}

#[gpui::test]
async fn a_moved_repository_shows_not_found_with_locate_and_remove(cx: &mut TestAppContext) {
    let (page, cx) = open_page(two_repositories_text, |_| {}, cx).await;
    let rows = page.view.read_with(cx, |view, _| view.rows().to_vec());
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].name, "healthy");
    assert_eq!(rows[0].problem(), None);
    assert!(!rows[0].offers_locate());
    assert_eq!(rows[1].name, "gone");
    assert_eq!(rows[1].problem().as_deref(), Some("Folder not found"));
    assert!(rows[1].offers_locate());
    redraw(cx);
    assert!(cx.debug_bounds("empty-state").is_none());
}

fn three_entries_text(root: &Path, moved: &str) -> String {
    let alpha = root.join("code").join("alpha");
    let omega = root.join("code").join("omega");
    format!(
        "{{\n  // my repositories\n  \"work\": {{\n    \"repositories\": [\n      {{ \"name\": \"alpha\", \"path\": {}, \"setup_command\": \"make\" }},\n      {{ \"name\": \"moved\", \"path\": {}, \"setup_command\": \"npm ci\", \"merge_is_ship\": false }}, // keep this note\n      {{ \"name\": \"omega\", \"path\": {} }}\n    ]\n  }}\n}}\n",
        json(alpha.to_str().unwrap()),
        json(moved),
        json(omega.to_str().unwrap()),
    )
}

fn moved_path(root: &Path) -> String {
    root.join("code")
        .join("old-place")
        .to_str()
        .unwrap()
        .to_string()
}

#[gpui::test]
async fn locate_rewrites_only_the_path_of_its_entry(cx: &mut TestAppContext) {
    let (page, cx) = open_page(
        |root| three_entries_text(root, &moved_path(root)),
        |_| {},
        cx,
    )
    .await;
    let initial = page.settings_text().await;
    let new_place = page.repository("new-place");

    page.view.update(cx, |view, cx| {
        assert_eq!(view.rows()[1].name, "moved");
        view.locate(1, new_place.clone(), cx)
    });
    cx.run_until_parked();

    let expected = initial.replace(
        &json(&moved_path(&page.root())),
        &json(new_place.to_str().unwrap()),
    );
    assert_ne!(expected, initial);
    assert_eq!(page.settings_text().await, expected);
    assert!(
        page.root()
            .join("code")
            .join("new-place")
            .join(".git")
            .exists()
    );
}

#[gpui::test]
async fn remove_asks_then_drops_only_its_entry(cx: &mut TestAppContext) {
    let (page, cx) = open_page(
        |root| {
            std::fs::create_dir_all(root.join("code").join("moved").join(".git")).unwrap();
            three_entries_text(root, root.join("code").join("moved").to_str().unwrap())
        },
        |_| {},
        cx,
    )
    .await;
    let initial = page.settings_text().await;

    page.view
        .update_in(cx, |view, window, cx| view.remove(1, window, cx));
    redraw(cx);
    assert_eq!(
        page.settings_text().await,
        initial,
        "nothing is written before the answer"
    );
    cx.simulate_keystrokes("y");
    cx.run_until_parked();

    let expected: String = initial
        .lines()
        .filter(|line| !line.contains("\"moved\""))
        .map(|line| format!("{line}\n"))
        .collect();
    assert_eq!(page.settings_text().await, expected);
    let document: serde_json::Value =
        settings::parse_json_with_comments(&page.settings_text().await).unwrap();
    let names: Vec<&str> = document["work"]["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["name"].as_str())
        .collect();
    assert_eq!(names, ["alpha", "omega"]);
    assert!(page.root().join("code").join("moved").join(".git").exists());
}

#[gpui::test]
async fn cancelling_remove_writes_nothing(cx: &mut TestAppContext) {
    let (page, cx) = open_page(
        |root| three_entries_text(root, &moved_path(root)),
        |_| {},
        cx,
    )
    .await;
    let initial = page.settings_text().await;

    for keys in ["n", "ctrl-g", "enter"] {
        page.view
            .update_in(cx, |view, window, cx| view.remove(1, window, cx));
        redraw(cx);
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        assert_eq!(page.settings_text().await, initial, "{keys} writes nothing");
    }
    assert_eq!(page.view.read_with(cx, |view, _| view.rows().len()), 3);
}

#[gpui::test]
async fn a_registered_section_renders_below_the_built_in_ones(cx: &mut TestAppContext) {
    let (page, cx) = open_page(
        |_| "{}".to_string(),
        |cx| {
            cx.update(|cx| {
                GeneralSettingsSections::register(
                    |_, _| {
                        div()
                            .debug_selector(|| "extra-section".into())
                            .child("Extra")
                            .into_any_element()
                    },
                    cx,
                )
            })
        },
        cx,
    )
    .await;
    redraw(cx);
    let repositories = cx
        .debug_bounds("section-repositories")
        .expect("the repositories section is drawn");
    let more = cx
        .debug_bounds("section-more")
        .expect("the more area is drawn");
    let extra = cx
        .debug_bounds("extra-section")
        .expect("the registered section is drawn");
    assert!(more.top() >= repositories.bottom());
    assert!(extra.top() >= more.top());
    assert!(extra.top() >= repositories.bottom());
    drop(page.workspace);
}

#[gpui::test]
async fn no_repositories_shows_the_empty_state(cx: &mut TestAppContext) {
    let (page, cx) = open_page(|_| "{}".to_string(), |_| {}, cx).await;
    redraw(cx);
    assert!(page.view.read_with(cx, |view, _| view.rows().is_empty()));
    assert!(cx.debug_bounds("empty-state").is_some());
    assert_eq!(crate::general::EMPTY_TEXT, "No repositories yet");
}

#[gpui::test]
async fn a_row_that_changed_meanwhile_is_left_alone(cx: &mut TestAppContext) {
    let (page, cx) = open_page(
        |root| three_entries_text(root, &moved_path(root)),
        |_| {},
        cx,
    )
    .await;
    let initial = page.settings_text().await;
    let new_place = page.repository("new-place");
    let stale = crate::general::RowKey {
        name: "moved".into(),
        path: page
            .root()
            .join("code")
            .join("somewhere-else")
            .to_str()
            .unwrap()
            .into(),
    };

    page.view
        .update(cx, |view, cx| view.locate_row(stale, new_place, cx));
    cx.run_until_parked();

    assert_eq!(page.settings_text().await, initial);
    assert!(last_toast(cx).contains("changed in the settings file meanwhile"));
}

/// Old-format projects, which need no git process.
fn no_project_repositories(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_default_settings(cx, |content| {
                content.project_repository.get_or_insert_default().enabled = Some(false);
            });
        });
    });
}

fn project_count(page: &Page) -> usize {
    std::fs::read_dir(page.root().join("work").join("projects"))
        .map(|entries| entries.count())
        .unwrap_or(0)
}

async fn document_of(page: &Page) -> serde_json::Value {
    settings::parse_json_with_comments(&page.settings_text().await).unwrap()
}

#[gpui::test]
async fn a_failed_settings_write_shows_a_toast_and_the_list_follows_the_store(
    cx: &mut TestAppContext,
) {
    let (page, cx) = open_page(
        |root| {
            std::fs::create_dir_all(root.join("code").join("moved").join(".git")).unwrap();
            three_entries_text(root, root.join("code").join("moved").to_str().unwrap())
        },
        |_| {},
        cx,
    )
    .await;
    let broken = "{ \"work\": ";
    page.reset_settings_file(broken).await;

    page.view
        .update_in(cx, |view, window, cx| view.remove(1, window, cx));
    redraw(cx);
    cx.simulate_keystrokes("y");
    cx.run_until_parked();

    assert!(
        last_toast(cx).contains("could not be parsed"),
        "{}",
        last_toast(cx)
    );
    assert_eq!(page.settings_text().await, broken);
    assert_eq!(page.view.read_with(cx, |view, _| view.rows().len()), 3);

    // The file is mended from outside; the page follows the store.
    let mended =
        "{ \"work\": { \"repositories\": [ { \"name\": \"only\", \"path\": \"/only\" } ] } }";
    page.reset_settings_file(mended).await;
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.set_user_settings(mended, cx).result().unwrap();
        });
    });
    cx.run_until_parked();
    let rows = page.view.read_with(cx, |view, _| view.rows().to_vec());
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "only");
}

#[gpui::test]
async fn a_path_that_cannot_be_read_shows_cannot_read(cx: &mut TestAppContext) {
    let (page, cx) = open_page(
        |_| {
            format!(
                "{{ \"work\": {{ \"repositories\": [ {{ \"name\": \"odd\", \"path\": {} }} ] }} }}",
                json("/odd\u{0}path")
            )
        },
        |_| {},
        cx,
    )
    .await;
    let rows = page.view.read_with(cx, |view, _| view.rows().to_vec());
    assert_eq!(rows.len(), 1);
    let problem = rows[0].problem().expect("a problem is shown");
    assert!(problem.starts_with("Cannot read"), "{problem}");
    assert!(rows[0].offers_locate());
}

#[gpui::test]
async fn a_row_not_yet_checked_offers_remove_and_no_locate(cx: &mut TestAppContext) {
    let (page, cx) = open_page(|_| "{}".to_string(), |_| {}, cx).await;
    let fresh =
        "{ \"work\": { \"repositories\": [ { \"name\": \"fresh\", \"path\": \"/fresh\" } ] } }";
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.set_user_settings(fresh, cx).result().unwrap();
        });
    });
    let unchecked = page.view.read_with(cx, |view, _| view.rows().to_vec());
    assert_eq!(unchecked.len(), 1);
    assert_eq!(unchecked[0].health, None);
    assert!(!unchecked[0].offers_locate());
    assert_eq!(crate::general::CHECKING_TEXT, "Checking...");

    cx.run_until_parked();
    let checked = page.view.read_with(cx, |view, _| view.rows().to_vec());
    assert!(checked[0].health.is_some());
    assert!(checked[0].offers_locate(), "the folder is not there");
}

#[gpui::test]
async fn the_empty_state_still_offers_add(cx: &mut TestAppContext) {
    let (_page, cx) = open_page(|_| "{}".to_string(), |_| {}, cx).await;
    redraw(cx);
    assert!(cx.debug_bounds("empty-state").is_some());
    assert!(cx.debug_bounds("add-repository").is_some());
}

#[gpui::test]
async fn add_of_a_git_folder_adds_the_entry_and_its_project(cx: &mut TestAppContext) {
    let (page, cx) = open_page(|_| "{}".to_string(), no_project_repositories, cx).await;
    let alpha = page.repository("alpha");

    page.view.update(cx, |view, cx| view.add(alpha.clone(), cx));
    cx.run_until_parked();

    let document = document_of(&page).await;
    assert_eq!(
        document["work"]["repositories"],
        serde_json::json!([{ "name": "alpha", "path": alpha.to_str().unwrap() }])
    );
    assert_eq!(project_count(&page), 1);
    let rows = page.view.read_with(cx, |view, _| view.rows().to_vec());
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "alpha");
}

#[gpui::test]
async fn add_neither_reverts_a_keymap_change_nor_writes_the_setup_marker(cx: &mut TestAppContext) {
    let (page, cx) = open_page(|_| "{}".to_string(), no_project_repositories, cx).await;
    let alpha = page.repository("alpha");

    page.view.update(cx, |view, cx| view.add(alpha, cx));
    page.view
        .update(cx, |view, cx| view.click_keymap(KeymapChoice::Vim, cx));
    cx.run_until_parked();

    let document = document_of(&page).await;
    assert_eq!(document["base_keymap"], "Vim");
    assert_eq!(
        document["work"]["repositories"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        page.view.read_with(cx, |view, _| view.selected().0),
        KeymapChoice::Vim
    );
    assert!(
        !page.root().join("state").exists(),
        "no setup marker is written"
    );
}

#[gpui::test]
async fn a_refused_add_writes_nothing(cx: &mut TestAppContext) {
    let (page, cx) = open_page(
        |root| {
            let listed = root.join("code").join("listed");
            std::fs::create_dir_all(listed.join(".git")).unwrap();
            let listed = std::fs::canonicalize(listed).unwrap();
            format!(
                "{{\n  \"work\": {{ \"repositories\": [ {{ \"name\": \"listed\", \"path\": {} }} ] }}\n}}\n",
                json(listed.to_str().unwrap())
            )
        },
        no_project_repositories,
        cx,
    )
    .await;
    let initial = page.settings_text().await;
    let listed = page.root().join("code").join("listed");
    let not_git = page.root().join("code").join("plain");
    std::fs::create_dir_all(&not_git).unwrap();

    for (picked, expected) in [
        (not_git, "git"),
        (listed, "Already listed as listed"),
        (page.root().join("code").join("missing"), "not found"),
    ] {
        page.view.update(cx, |view, cx| view.add(picked, cx));
        cx.run_until_parked();
        assert!(
            last_toast(cx).contains(expected),
            "{expected}: {}",
            last_toast(cx)
        );
        assert_eq!(page.settings_text().await, initial);
        assert_eq!(project_count(&page), 0);
    }
    assert!(!page.root().join("state").exists());
}
