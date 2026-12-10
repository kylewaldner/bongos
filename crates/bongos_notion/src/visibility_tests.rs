//! Tests of the question asked before a human-only note is sent to Notion.

use std::cell::RefCell;
use std::fs;
use std::path::Path;
use std::rc::Rc;

use bongos_minibuffer::{HistoryStore, SessionView};
use db::kvp::KeyValueStore;
use gpui::{BorrowAppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use project::Project;
use settings::SettingsStore;
use tempfile::TempDir;
use workspace::{AppState, MultiWorkspace, Workspace};
use zed_actions::minibuffer;

use crate::visibility::{CONFIRM_HOST, Confirmation, confirm_human_only, human_only_question};

type Log = Rc<RefCell<Vec<Confirmation>>>;

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A task directory holding `notes/shared.md`, shared, and `notes/private.md`, human-only.
fn task_dir(temp: &TempDir) -> std::path::PathBuf {
    let dir = temp.path().join("task");
    write(
        &dir.join("task.toml"),
        "schema = 1\nid = \"t1\"\ngoal = \"Goal\"\nkind = \"pr-ship\"\nstatus = \"open\"\n\
         created = 2020-01-01T10:00:00Z\n",
    );
    write(&dir.join("notes/shared.md"), "# Shared\n");
    write(&dir.join("notes/private.md"), "# Private\n");
    write(
        &dir.join("artifacts.toml"),
        "schema = 1\n[[artifact]]\npath = \"notes/shared.md\"\nvisibility = \"shared\"\n\
         [[artifact]]\npath = \"notes/private.md\"\nvisibility = \"human-only\"\n",
    );
    dir
}

async fn window(cx: &mut TestAppContext) -> (Entity<Workspace>, VisualTestContext) {
    let store = HistoryStore::new(KeyValueStore::open_test_db("notion_confirm").await);
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        store.install(cx);
        app_state
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![CONFIRM_HOST.to_string()]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    (workspace, cx)
}

fn confirm(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
    dir: &Path,
    relative: &str,
    log: &Log,
) {
    let log = log.clone();
    workspace.update_in(cx, |workspace, window, cx| {
        confirm_human_only(
            dir,
            relative,
            "Private",
            move |outcome, _, _| log.borrow_mut().push(outcome),
            workspace,
            window,
            cx,
        )
    });
    cx.run_until_parked();
}

fn prompt(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<String> {
    workspace.read_with(cx, |workspace, cx| {
        let view = workspace.active_modal::<SessionView>(cx)?;
        Some(view.read(cx).prompt_text().to_string())
    })
}

#[gpui::test]
async fn a_human_only_note_asks_and_no_refuses(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let dir = task_dir(&temp);
    let (workspace, mut cx) = window(cx).await;
    let cx = &mut cx;
    let log = Log::default();

    confirm(&workspace, cx, &dir, "private.md", &log);
    let asked = prompt(&workspace, cx).expect("the question is open");
    assert!(
        asked.contains("\"Private\" is human-only. Send it to Notion?"),
        "{asked:?}"
    );
    assert!(
        log.borrow().is_empty(),
        "nothing is decided before the answer"
    );
    cx.simulate_input("no");
    cx.dispatch_action(minibuffer::Confirm);
    cx.run_until_parked();
    assert_eq!(*log.borrow(), [Confirmation::Refuse]);
}

#[gpui::test]
async fn yes_proceeds_and_a_cancel_refuses(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let dir = task_dir(&temp);
    let (workspace, mut cx) = window(cx).await;
    let cx = &mut cx;
    let log = Log::default();

    confirm(&workspace, cx, &dir, "private.md", &log);
    cx.simulate_input("yes");
    cx.dispatch_action(minibuffer::Confirm);
    cx.run_until_parked();
    confirm(&workspace, cx, &dir, "private.md", &log);
    cx.dispatch_action(minibuffer::Cancel);
    cx.run_until_parked();
    assert_eq!(*log.borrow(), [Confirmation::Proceed, Confirmation::Refuse]);
}

#[gpui::test]
async fn a_shared_note_asks_nothing(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let dir = task_dir(&temp);
    let (workspace, mut cx) = window(cx).await;
    let cx = &mut cx;
    let log = Log::default();

    confirm(&workspace, cx, &dir, "shared.md", &log);
    assert_eq!(*log.borrow(), [Confirmation::Proceed]);
    assert_eq!(prompt(&workspace, cx), None);
}

#[test]
fn the_question_names_the_note() {
    assert_eq!(
        human_only_question("Plan"),
        "\"Plan\" is human-only. Send it to Notion?"
    );
}

#[test]
fn a_note_without_an_entry_counts_as_human_only() {
    let temp = TempDir::new().unwrap();
    let dir = task_dir(&temp);
    assert!(crate::visibility::is_human_only(&dir, "missing.md"));
    assert!(crate::visibility::is_human_only(&dir, "private.md"));
    assert!(!crate::visibility::is_human_only(&dir, "shared.md"));
}
