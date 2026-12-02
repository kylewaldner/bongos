//! Tests of the notes list: its rows by prefix argument and focus, the filter words, opening a
//! link, the secondary actions and the preselected note.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use bongos_emacs_model::prefix_arg::PrefixArg;
use bongos_notes_model::PrefixChoice;
use db::kvp::KeyValueStore;
use gpui::{TestAppContext, VisualTestContext};
use project::Project;
use workspace::{AppState, MultiWorkspace};

use crate::list::{
    choice_for, list_actions, list_rows, open_entry_recording, window_workspace, preselect_index, read_last_opened,
    register_notion_actions, scan_scopes, set_docs_home_probe, write_last_opened,
};
use crate::notion::{FakeNotionBridge, set_notion_bridge};
use crate::scope::{Scope, ScopeKind, Scopes};

fn make_scope(root: &Path, name: &str, kind: ScopeKind, archived: bool) -> Scope {
    let dir = root.join(name);
    fs::create_dir_all(dir.join("notes")).unwrap();
    Scope {
        kind,
        directory: dir.join("notes"),
        id: name.to_string(),
        title: name.to_string(),
        writable: true,
        archived,
    }
}

fn write_note(scope: &Scope, file: &str, text: &str) {
    fs::write(scope.directory.join(file), text).unwrap();
}

fn link(url: &str, title: &str, kind: &str) -> String {
    format!("url = \"{url}\"\ntitle = \"{title}\"\nkind = \"{kind}\"\n")
}

fn now() -> std::time::SystemTime {
    UNIX_EPOCH + Duration::from_secs(4_000_000_000)
}

fn rows_of(
    scopes: &Scopes,
    has_focus: bool,
    choice: PrefixChoice,
    filter: &str,
) -> Vec<(String, String)> {
    let listed = scan_scopes(scopes, has_focus, |_, _| false);
    list_rows(&listed, choice, filter, now(), 0)
        .into_iter()
        .map(|row| (row.row.primary, row.row.secondary))
        .collect()
}

fn task_and_project(root: &Path) -> Scopes {
    let task = make_scope(root, "task-a", ScopeKind::Task, false);
    let project = make_scope(root, "proj-p", ScopeKind::Project, false);
    write_note(&task, "t.md", "# Task note\n");
    write_note(&project, "p.md", "# Project note\n");
    Scopes {
        task: Some(task),
        chosen: Vec::new(),
        projects: vec![project],
        error: None,
    }
}

fn press_twice() -> PrefixArg {
    let mut prefix = PrefixArg::universal();
    assert!(prefix.press_universal());
    prefix
}

#[test]
fn no_prefix_lists_task_then_project_with_scope_words() {
    let root = tempfile::tempdir().unwrap();
    let scopes = task_and_project(root.path());
    let choice = choice_for(None);
    assert_eq!(choice, PrefixChoice::All);
    let rows = rows_of(&scopes, true, choice, "");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].0, "Task note");
    assert!(rows[0].1.starts_with("task · "), "{}", rows[0].1);
    assert_eq!(rows[1].0, "Project note");
    assert!(rows[1].1.starts_with("project · "), "{}", rows[1].1);
}

#[test]
fn c_u_lists_the_task_only() {
    let root = tempfile::tempdir().unwrap();
    let scopes = task_and_project(root.path());
    let choice = choice_for(Some(PrefixArg::universal()));
    assert_eq!(choice, PrefixChoice::TaskOnly);
    let rows = rows_of(&scopes, true, choice, "");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "Task note");
}

#[test]
fn c_u_c_u_lists_the_project_only() {
    let root = tempfile::tempdir().unwrap();
    let scopes = task_and_project(root.path());
    let choice = choice_for(Some(press_twice()));
    assert_eq!(choice, PrefixChoice::ProjectOnly);
    let rows = rows_of(&scopes, true, choice, "");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "Project note");
}

#[test]
fn no_focus_lists_every_project_with_archived_marked() {
    let root = tempfile::tempdir().unwrap();
    let live = make_scope(root.path(), "live", ScopeKind::Project, false);
    let old = make_scope(root.path(), "old", ScopeKind::Project, true);
    write_note(&live, "a.md", "# Live note\n");
    write_note(&old, "b.md", "# Old note\n");
    let scopes = Scopes {
        task: None,
        chosen: Vec::new(),
        projects: vec![live, old],
        error: None,
    };
    let rows = rows_of(&scopes, false, PrefixChoice::All, "");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].0, "Live note");
    assert!(rows[0].1.starts_with("live · "), "{}", rows[0].1);
    assert_eq!(rows[1].0, "Old note");
    assert!(rows[1].1.starts_with("old archived · "), "{}", rows[1].1);
}

#[test]
fn filter_words_match_locked_and_notion() {
    let root = tempfile::tempdir().unwrap();
    let task = make_scope(root.path(), "task-a", ScopeKind::Task, false);
    write_note(&task, "secret.md", "# Secret\n");
    write_note(&task, "plain.md", "# Plain\n");
    write_note(
        &task,
        "spec.link.toml",
        &link("https://www.notion.so/spec", "Spec", "page"),
    );
    let scopes = Scopes {
        task: Some(task),
        chosen: Vec::new(),
        projects: Vec::new(),
        error: None,
    };
    let listed = scan_scopes(&scopes, true, |_, entry| entry.path.ends_with("secret.md"));
    let find = |filter: &str| -> Vec<String> {
        list_rows(&listed, PrefixChoice::All, filter, now(), 0)
            .into_iter()
            .map(|row| row.row.primary)
            .collect()
    };
    assert_eq!(find("locked"), vec!["Secret"]);
    assert_eq!(find("notion"), vec!["Spec"]);
    assert_eq!(find("").len(), 3);
}

#[gpui::test]
fn return_on_a_link_opens_the_url_and_no_pane(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let task = make_scope(root.path(), "task-a", ScopeKind::Task, false);
    write_note(
        &task,
        "site.link.toml",
        &link("https://example.com/page", "Site", "link"),
    );
    let scopes = Scopes {
        task: Some(task),
        chosen: Vec::new(),
        projects: Vec::new(),
        error: None,
    };
    let listed = scan_scopes(&scopes, true, |_, _| false);
    let rows = list_rows(&listed, PrefixChoice::All, "", now(), 0);
    assert_eq!(rows.len(), 1);
    let windows_before = cx.update(|cx| cx.windows().len());
    let window = cx.add_empty_window();
    let scope = rows[0].scope.clone();
    let entry = rows[0].entry.clone();
    window.update(|window, cx| open_entry_recording(&scope, &entry, None, window, cx));
    assert_eq!(cx.opened_url().as_deref(), Some("https://example.com/page"));
    assert_eq!(cx.update(|cx| cx.windows().len()), windows_before + 1);
}

#[gpui::test]
async fn opening_a_text_note_finds_the_workspace_under_a_multi_workspace_root(
    cx: &mut TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    let root_path = fs::canonicalize(root.path()).unwrap();
    let task = make_scope(&root_path, "task-a", ScopeKind::Task, false);
    write_note(&task, "plain.md", "# Plain\n");
    let scopes = Scopes {
        task: Some(task.clone()),
        chosen: Vec::new(),
        projects: Vec::new(),
        error: None,
    };
    let listed = scan_scopes(&scopes, true, |_, _| false);
    let rows = list_rows(&listed, PrefixChoice::All, "", now(), 0);
    assert_eq!(rows.len(), 1);
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        app_state
    });
    app_state
        .fs
        .as_fake()
        .insert_tree(
            &root_path,
            serde_json::json!({ "task-a": { "notes": { "plain.md": "# Plain\n" } } }),
        )
        .await;
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    // The root of the window is the multi-workspace, not a workspace.
    let found = cx.update(|window, cx| window_workspace(window, cx));
    assert_eq!(found, Some(workspace.clone()));

    let scope = rows[0].scope.clone();
    let entry = rows[0].entry.clone();
    cx.update(|window, cx| open_entry_recording(&scope, &entry, None, window, cx));
    cx.run_until_parked();
    let opened: Vec<PathBuf> = cx.update(|_, cx| {
        let workspace = workspace.read(cx);
        workspace
            .active_pane()
            .read(cx)
            .items()
            .filter_map(|item| {
                let path = item.project_path(cx)?;
                project.read(cx).absolute_path(&path, cx)
            })
            .collect()
    });
    assert_eq!(opened, vec![root_path.join("task-a/notes/plain.md")]);
}

#[gpui::test]
fn pull_and_push_are_offered_by_kind_bridge_and_docs_home(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let task = make_scope(root.path(), "task-a", ScopeKind::Task, false);
    write_note(
        &task,
        "page.link.toml",
        &link("https://www.notion.so/page", "Page", "page"),
    );
    write_note(&task, "local.md", "# Local\n");
    fs::write(
        task.directory.join(".local.md.notion.toml"),
        "url = \"https://www.notion.so/local\"\n",
    )
    .unwrap();
    write_note(&task, "text.md", "# Text\n");
    let scopes = Scopes {
        task: Some(task),
        chosen: Vec::new(),
        projects: Vec::new(),
        error: None,
    };
    let listed = scan_scopes(&scopes, true, |_, _| false);
    let rows = list_rows(&listed, PrefixChoice::All, "", now(), 0);
    let by_title = |title: &str| rows.iter().find(|row| row.row.primary == title).unwrap();
    let offered = |title: &str, cx: &TestAppContext| -> Vec<&'static str> {
        let row = by_title(title);
        cx.update(|cx| {
            list_actions(&row.scope, &row.entry, cx)
                .into_iter()
                .map(|action| action.name)
                .collect()
        })
    };
    cx.update(register_notion_actions);

    assert!(offered("Page", cx).is_empty(), "no bridge yet");
    assert!(offered("Local", cx).is_empty(), "no bridge yet");

    cx.update(|cx| set_notion_bridge(Arc::new(FakeNotionBridge::new()), cx));
    assert_eq!(offered("Page", cx), vec!["notion: pull"]);
    assert_eq!(offered("Local", cx), vec!["notion: push"]);
    assert!(offered("Text", cx).is_empty());

    cx.update(|cx| set_docs_home_probe(Arc::new(|_, _| true), cx));
    assert!(offered("Page", cx).is_empty(), "docs home is git");
    assert!(offered("Local", cx).is_empty(), "docs home is git");
}

#[gpui::test]
async fn the_last_opened_note_is_preselected(_cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let task = make_scope(root.path(), "task-a", ScopeKind::Task, false);
    write_note(&task, "a.md", "# Alpha\n");
    write_note(&task, "b.md", "# Beta\n");
    write_note(&task, "c.md", "# Gamma\n");
    let scopes = Scopes {
        task: Some(task.clone()),
        chosen: Vec::new(),
        projects: Vec::new(),
        error: None,
    };
    let listed = scan_scopes(&scopes, true, |_, _| false);
    let rows = list_rows(&listed, PrefixChoice::All, "", now(), 0);
    let store = KeyValueStore::open_test_db("notes_list_last_opened").await;

    assert_eq!(
        preselect_index(&rows, |id| read_last_opened(&store, id)),
        None
    );

    let beta = rows.iter().find(|row| row.row.primary == "Beta").unwrap();
    write_last_opened(&store, &beta.scope, &beta.entry)
        .await
        .unwrap();
    assert_eq!(read_last_opened(&store, "task-a").as_deref(), Some("b.md"));
    let index = preselect_index(&rows, |id| read_last_opened(&store, id)).unwrap();
    assert_eq!(rows[index].row.primary, "Beta");
}
