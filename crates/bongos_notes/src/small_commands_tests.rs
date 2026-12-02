//! Tests of the small notes commands: open in browser, open folder, reveal in the file manager,
//! insert reference, and the M-o entries of the list.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use bongos_minibuffer::minibuffer_for_window;
use bongos_notes_model::PrefixChoice;
use editor::Editor;
use gpui::{Entity, TestAppContext, VisualContext as _, VisualTestContext, WindowHandle};
use project::Project;
use serde_json::json;
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::list::{ListRow, list_actions, list_rows, scan_scopes};
use crate::scope::{Scope, ScopeKind, Scopes};
use crate::small_commands::{
    NO_EDITOR_MESSAGE, NO_LINK_MESSAGE, insert_reference, open_folder, open_in_browser,
    reveal_in_file_manager, set_system_opener,
};

fn make_scope(root: &Path, name: &str, kind: ScopeKind) -> Scope {
    let dir = root.join(name);
    fs::create_dir_all(dir.join("notes")).unwrap();
    Scope {
        kind,
        directory: dir.join("notes"),
        id: name.to_string(),
        title: name.to_string(),
        writable: true,
        archived: false,
    }
}

fn write_note(scope: &Scope, file: &str, text: &str) {
    fs::write(scope.directory.join(file), text).unwrap();
}

fn rows_of(scope: &Scope, kind_is_task: bool) -> Vec<ListRow> {
    let scopes = if kind_is_task {
        Scopes {
            task: Some(scope.clone()),
            chosen: Vec::new(),
            projects: Vec::new(),
            error: None,
        }
    } else {
        Scopes {
            task: None,
            chosen: Vec::new(),
            projects: vec![scope.clone()],
            error: None,
        }
    };
    let listed = scan_scopes(&scopes, true, |_, _| false);
    let now = UNIX_EPOCH + Duration::from_secs(4_000_000_000);
    list_rows(&listed, PrefixChoice::All, "", now, 0)
}

fn row_titled<'a>(rows: &'a [ListRow], title: &str) -> &'a ListRow {
    rows.iter()
        .find(|row| row.row.primary == title)
        .unwrap_or_else(|| panic!("a row titled {title}"))
}

struct Harness {
    app_state: Arc<AppState>,
    workspace: Entity<Workspace>,
    cx: VisualTestContext,
}

async fn harness(cx: &mut TestAppContext) -> Harness {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        bongos_emacs::init(cx);
        bongos_minibuffer::init(cx);
        crate::init(cx);
        app_state
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx);
    Harness {
        app_state,
        workspace,
        cx,
    }
}

fn echoed(cx: &mut VisualTestContext) -> Option<String> {
    let strip = cx
        .update(|window, cx| minibuffer_for_window(window.window_handle(), cx))
        .expect("the window has a strip");
    strip.read_with(cx, |strip, _| {
        strip
            .messages()
            .into_iter()
            .next()
            .map(|line| line.text.to_string())
    })
}

#[gpui::test]
async fn open_in_browser_on_a_pulled_page_uses_the_sidecar_url(cx: &mut TestAppContext) {
    let mut h = harness(cx).await;
    let root = tempfile::tempdir().unwrap();
    let task = make_scope(root.path(), "task-a", ScopeKind::Task);
    write_note(&task, "page.md", "# Page\n");
    write_note(
        &task,
        ".page.md.notion.toml",
        "url = \"https://www.notion.so/page-123\"\n",
    );
    let rows = rows_of(&task, true);
    let row = row_titled(&rows, "Page");
    h.cx.update(|window, cx| open_in_browser(&row.scope, &row.entry, window, cx));
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://www.notion.so/page-123")
    );
}

#[gpui::test]
async fn open_in_browser_on_a_plain_note_echoes_that_it_has_no_link(cx: &mut TestAppContext) {
    let mut h = harness(cx).await;
    let root = tempfile::tempdir().unwrap();
    let task = make_scope(root.path(), "task-a", ScopeKind::Task);
    write_note(&task, "plain.md", "# Plain\n");
    let rows = rows_of(&task, true);
    let row = row_titled(&rows, "Plain");
    h.cx.update(|window, cx| open_in_browser(&row.scope, &row.entry, window, cx));
    h.cx.run_until_parked();
    assert_eq!(echoed(&mut h.cx).as_deref(), Some(NO_LINK_MESSAGE));
    assert_eq!(NO_LINK_MESSAGE, "This note has no link.");
    assert_eq!(cx.opened_url(), None);
}

#[gpui::test]
async fn open_folder_creates_notes_and_adds_it_as_a_visible_folder(cx: &mut TestAppContext) {
    let mut h = harness(cx).await;
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("task-a").join("notes");
    let scope = Scope {
        kind: ScopeKind::Task,
        directory: directory.clone(),
        id: "task-a".to_string(),
        title: "task-a".to_string(),
        writable: true,
        archived: false,
    };
    h.app_state
        .fs
        .as_fake()
        .insert_tree(&directory, json!({}))
        .await;
    assert!(!directory.exists());

    h.workspace.update_in(&mut h.cx, |workspace, window, cx| {
        open_folder(&scope, workspace, window, cx)
    });
    h.cx.run_until_parked();

    assert!(directory.is_dir(), "the notes folder was created");
    let folders: Vec<PathBuf> = h.workspace.read_with(&h.cx, |workspace, cx| {
        workspace
            .project()
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
            .collect()
    });
    assert_eq!(folders, vec![directory]);
}

#[gpui::test]
async fn reveal_hands_the_notes_folder_to_the_system_opener(cx: &mut TestAppContext) {
    let mut h = harness(cx).await;
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("proj-p").join("notes");
    let scope = Scope {
        kind: ScopeKind::Project,
        directory: directory.clone(),
        id: "proj-p".to_string(),
        title: "proj-p".to_string(),
        writable: true,
        archived: false,
    };
    let opened: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
    let record = opened.clone();
    cx.update(|cx| {
        set_system_opener(
            Arc::new(move |path| record.lock().unwrap().push(path.to_path_buf())),
            cx,
        )
    });
    h.cx.update(|window, cx| reveal_in_file_manager(&scope, window, cx));
    assert_eq!(*opened.lock().unwrap(), vec![directory.clone()]);
    assert!(directory.is_dir(), "the folder was created");
}

#[gpui::test]
async fn insert_reference_writes_the_notes_path_at_point(cx: &mut TestAppContext) {
    let mut h = harness(cx).await;
    let root = tempfile::tempdir().unwrap();
    let task = make_scope(root.path(), "task-a", ScopeKind::Task);
    write_note(&task, "spec.md", "# Spec\n");
    let rows = rows_of(&task, true);
    let row = row_titled(&rows, "Spec");

    h.cx.update(|window, cx| insert_reference(&row.scope, &row.entry, Some(&task), window, cx));
    h.cx.run_until_parked();
    assert_eq!(echoed(&mut h.cx).as_deref(), Some(NO_EDITOR_MESSAGE));
    assert_eq!(NO_EDITOR_MESSAGE, "No editor to insert into.");

    let editor =
        h.cx.new_window_entity(|window, cx| Editor::single_line(window, cx));
    h.workspace.update_in(&mut h.cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx)
    });
    h.cx.update(|window, cx| insert_reference(&row.scope, &row.entry, Some(&task), window, cx));
    assert_eq!(
        editor.read_with(&h.cx, |editor, cx| editor.text(cx)),
        "notes/spec.md"
    );
}

#[gpui::test]
async fn a_shadowed_project_note_inserts_its_absolute_path(cx: &mut TestAppContext) {
    let mut h = harness(cx).await;
    let root = tempfile::tempdir().unwrap();
    let task = make_scope(root.path(), "task-a", ScopeKind::Task);
    let project = make_scope(root.path(), "proj-p", ScopeKind::Project);
    write_note(&task, "spec.md", "# Task spec\n");
    write_note(&project, "spec.md", "# Project spec\n");
    write_note(&project, "other.md", "# Other\n");
    let rows = rows_of(&project, false);
    let shadowed = row_titled(&rows, "Project spec");
    let unshadowed = row_titled(&rows, "Other");

    let editor =
        h.cx.new_window_entity(|window, cx| Editor::single_line(window, cx));
    h.workspace.update_in(&mut h.cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx)
    });
    h.cx.update(|window, cx| {
        insert_reference(&shadowed.scope, &shadowed.entry, Some(&task), window, cx)
    });
    assert_eq!(
        editor.read_with(&h.cx, |editor, cx| editor.text(cx)),
        project.directory.join("spec.md").to_string_lossy()
    );

    editor.update_in(&mut h.cx, |editor, window, cx| {
        editor.set_text("", window, cx)
    });
    h.cx.update(|window, cx| {
        insert_reference(
            &unshadowed.scope,
            &unshadowed.entry,
            Some(&task),
            window,
            cx,
        )
    });
    assert_eq!(
        editor.read_with(&h.cx, |editor, cx| editor.text(cx)),
        "notes/other.md"
    );
}

#[gpui::test]
async fn the_list_offers_open_in_browser_and_insert_reference(cx: &mut TestAppContext) {
    let _h = harness(cx).await;
    let root = tempfile::tempdir().unwrap();
    let task = make_scope(root.path(), "task-a", ScopeKind::Task);
    write_note(&task, "page.md", "# Page\n");
    write_note(
        &task,
        ".page.md.notion.toml",
        "url = \"https://www.notion.so/page-123\"\n",
    );
    write_note(&task, "plain.md", "# Plain\n");
    let rows = rows_of(&task, true);
    let names = |title: &str, cx: &TestAppContext| -> Vec<&'static str> {
        let row = row_titled(&rows, title);
        cx.update(|cx| {
            list_actions(&row.scope, &row.entry, cx)
                .into_iter()
                .map(|action| action.name)
                .collect()
        })
    };
    let page = names("Page", cx);
    assert!(page.contains(&"open in browser"), "{page:?}");
    assert!(page.contains(&"insert reference"), "{page:?}");
    let plain = names("Plain", cx);
    assert!(plain.contains(&"insert reference"), "{plain:?}");
    assert!(!plain.contains(&"open in browser"), "{plain:?}");
}
