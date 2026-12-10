//! The recovery offer at the first window of a start: what it offers, how each file is labelled,
//! what each answer does to the files and buffers, and what it leaves alone.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use bongos_minibuffer::ReadKeyView;
use editor::Editor;
use gpui::{Entity, TestAppContext, VisualTestContext};
use language::Buffer;
use util::path;
use workspace::{AppState, OpenResult};

use crate::session_tests::{Harness, init_harness, open_window, set_server_enabled};
use crate::{
    DataDir, RecoveryRecord, offer_recovery_at_first_window, recovery_file, set_aside_leftovers,
};

fn data_dir(harness: &Harness) -> DataDir {
    DataDir::At(harness.data_dir.path().to_path_buf())
}

/// Writes `record` as the recovery file `key` a crashed run left behind.
fn leave_file(harness: &Harness, key: &str, record: &RecoveryRecord) {
    let dir = harness.recovery_dir();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        recovery_file(&dir, key),
        serde_json::to_vec(record).unwrap(),
    )
    .unwrap();
}

fn record(path: Option<&str>, text: &str, base_mtime: Option<fs::MTime>) -> RecoveryRecord {
    RecoveryRecord {
        path: path.map(PathBuf::from),
        text: text.to_string(),
        base_mtime,
        saved_at: SystemTime::now(),
    }
}

async fn mtime(app_state: &Arc<AppState>, file: &str) -> fs::MTime {
    app_state
        .fs
        .metadata(Path::new(file))
        .await
        .unwrap()
        .expect("the file exists")
        .mtime
}

/// The names of the files in `dir`, sorted; empty when it does not exist.
fn file_names(dir: &Path) -> Vec<String> {
    let mut names = match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("reading {dir:?}: {error}"),
    };
    names.sort();
    names
}

/// The files the start set aside, then the first window, as the app does it: the files move
/// before the window opens and the offer runs in it.
async fn start(
    app_state: &Arc<AppState>,
    harness: &Harness,
    cx: &mut TestAppContext,
) -> OpenResult {
    let leftovers = cx
        .update(|cx| set_aside_leftovers(cx))
        .expect("files were left");
    assert_eq!(
        file_names(&harness.recovery_dir()),
        Vec::<String>::new(),
        "the files moved out of the recovery directory"
    );
    let window = open_window(app_state, cx).await;
    let fs = app_state.fs.clone();
    cx.update(|cx| offer_recovery_at_first_window(leftovers, fs, cx));
    cx.run_until_parked();
    window
}

fn open_question(window: &OpenResult, cx: &mut TestAppContext) -> Option<String> {
    window.workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<ReadKeyView>(cx)
            .map(|view| view.read(cx).prompt_text().to_string())
    })
}

fn answer(window: &OpenResult, keys: &str, cx: &mut TestAppContext) {
    let mut window = VisualTestContext::from_window(window.window.into(), cx);
    window.simulate_keystrokes(keys);
    window.run_until_parked();
}

/// The buffers the window's editor tabs show.
fn shown_buffers(window: &OpenResult, cx: &mut TestAppContext) -> Vec<Entity<Buffer>> {
    window.workspace.read_with(cx, |workspace, cx| {
        workspace
            .items(cx)
            .filter_map(|item| item.act_as::<Editor>(cx))
            .filter_map(|editor| editor.read(cx).buffer().read(cx).as_singleton())
            .collect()
    })
}

/// Each shown buffer's path (`None` when untitled), text and whether it has unsaved edits.
fn shown(window: &OpenResult, cx: &mut TestAppContext) -> Vec<(Option<PathBuf>, String, bool)> {
    let buffers = shown_buffers(window, cx);
    let mut shown = buffers
        .iter()
        .map(|buffer| {
            buffer.read_with(cx, |buffer, cx| {
                (
                    buffer.file().map(|file| file.full_path(cx)),
                    buffer.text(),
                    buffer.is_dirty(),
                )
            })
        })
        .collect::<Vec<_>>();
    shown.sort();
    shown
}

async fn init_test(cx: &mut TestAppContext) -> (Arc<AppState>, Harness) {
    let (app_state, harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    (app_state, harness)
}

#[gpui::test]
async fn test_crashed_run_files_are_offered_at_the_first_window(cx: &mut TestAppContext) {
    let (app_state, harness) = init_test(cx).await;
    leave_file(
        &harness,
        "a",
        &record(Some(path!("/root/a.txt")), "crashed a\n", None),
    );
    leave_file(&harness, "u", &record(None, "scratch notes", None));

    let window = start(&app_state, &harness, cx).await;
    assert_eq!(
        open_question(&window, cx).as_deref(),
        Some(concat!(
            "Recover 2 unsaved buffers? [",
            path!("/root/a.txt"),
            ", untitled] "
        )),
    );
    // Unanswered, as when the app crashes or quits during the question: both files wait for the
    // next start.
    assert_eq!(
        file_names(&data_dir(&harness).offered_dir()),
        vec!["a.json", "u.json"]
    );
    let next = cx
        .update(|cx| set_aside_leftovers(cx))
        .expect("still waiting");
    assert_eq!(next.dir(), data_dir(&harness).offered_dir());
}

#[gpui::test]
async fn test_yes_restores_the_text_as_unsaved(cx: &mut TestAppContext) {
    let (app_state, harness) = init_test(cx).await;
    leave_file(
        &harness,
        "a",
        &record(Some(path!("/root/a.txt")), "crashed a\n", None),
    );
    leave_file(&harness, "u", &record(None, "scratch notes", None));

    let window = start(&app_state, &harness, cx).await;
    answer(&window, "y", cx);

    assert_eq!(open_question(&window, cx), None);
    assert_eq!(
        shown(&window, cx),
        vec![
            (None, "scratch notes".to_string(), true),
            (
                Some(PathBuf::from("root/a.txt")),
                "crashed a\n".to_string(),
                true
            ),
        ]
    );
    assert_eq!(
        file_names(&data_dir(&harness).offered_dir()),
        Vec::<String>::new()
    );
    // Both buffers keep recovery files of their own, so the text stays safe.
    let mut texts = file_names(&harness.recovery_dir())
        .into_iter()
        .map(|name| {
            let contents = std::fs::read(harness.recovery_dir().join(name)).unwrap();
            serde_json::from_slice::<RecoveryRecord>(&contents)
                .unwrap()
                .text
        })
        .collect::<Vec<_>>();
    texts.sort();
    assert_eq!(texts, vec!["crashed a\n", "scratch notes"]);
}

#[gpui::test]
async fn test_no_deletes_the_files(cx: &mut TestAppContext) {
    let (app_state, harness) = init_test(cx).await;
    leave_file(
        &harness,
        "a",
        &record(Some(path!("/root/a.txt")), "crashed a\n", None),
    );
    leave_file(&harness, "u", &record(None, "scratch notes", None));

    let window = start(&app_state, &harness, cx).await;
    answer(&window, "n", cx);

    assert_eq!(open_question(&window, cx), None);
    assert_eq!(shown(&window, cx), Vec::new());
    assert_eq!(
        file_names(&data_dir(&harness).offered_dir()),
        Vec::<String>::new()
    );
    assert_eq!(file_names(&harness.recovery_dir()), Vec::<String>::new());
    assert!(cx.update(|cx| set_aside_leftovers(cx)).is_none());
}

#[gpui::test]
async fn test_a_file_changed_since_is_labelled(cx: &mut TestAppContext) {
    let (app_state, harness) = init_test(cx).await;
    let a_base = mtime(&app_state, path!("/root/a.txt")).await;
    let b_base = mtime(&app_state, path!("/root/b.txt")).await;
    // a.txt changes on disk after the crashed run read it; b.txt does not.
    app_state
        .fs
        .as_fake()
        .insert_file(path!("/root/a.txt"), b"changed on disk\n".to_vec())
        .await;
    assert_ne!(mtime(&app_state, path!("/root/a.txt")).await, a_base);
    leave_file(
        &harness,
        "a",
        &record(Some(path!("/root/a.txt")), "crashed a\n", Some(a_base)),
    );
    leave_file(
        &harness,
        "b",
        &record(Some(path!("/root/b.txt")), "crashed b\n", Some(b_base)),
    );

    let window = start(&app_state, &harness, cx).await;
    assert_eq!(
        open_question(&window, cx).as_deref(),
        Some(concat!(
            "Recover 2 unsaved buffers? [",
            path!("/root/a.txt"),
            " (file changed since), ",
            path!("/root/b.txt"),
            "] "
        )),
    );
}

#[gpui::test]
async fn test_a_corrupt_recovery_file_is_skipped_and_kept(cx: &mut TestAppContext) {
    let (app_state, harness) = init_test(cx).await;
    leave_file(
        &harness,
        "a",
        &record(Some(path!("/root/a.txt")), "crashed a\n", None),
    );
    let dir = harness.recovery_dir();
    std::fs::write(recovery_file(&dir, "broken"), b"{\"path\": nul").unwrap();

    let window = start(&app_state, &harness, cx).await;
    assert_eq!(
        open_question(&window, cx).as_deref(),
        Some(concat!(
            "Recover 1 unsaved buffer? [",
            path!("/root/a.txt"),
            "] "
        )),
    );
    answer(&window, "n", cx);

    let offered = data_dir(&harness).offered_dir();
    assert_eq!(file_names(&offered), vec!["broken.json"]);
    assert_eq!(
        std::fs::read(offered.join("broken.json")).unwrap(),
        b"{\"path\": nul"
    );
    // A start with only the corrupt file left asks nothing.
    let leftovers = cx
        .update(|cx| set_aside_leftovers(cx))
        .expect("the corrupt file waits");
    let fs = app_state.fs.clone();
    cx.update(|cx| offer_recovery_at_first_window(leftovers, fs, cx));
    cx.run_until_parked();
    assert_eq!(open_question(&window, cx), None);
    assert_eq!(file_names(&offered), vec!["broken.json"]);
}

#[gpui::test]
async fn test_nothing_is_offered_without_files_or_with_the_server_off(cx: &mut TestAppContext) {
    let (_app_state, harness) = init_harness(cx).await;
    // The server is off: a file an earlier run left stays where it is.
    leave_file(
        &harness,
        "a",
        &record(Some(path!("/root/a.txt")), "crashed a\n", None),
    );
    assert!(cx.update(|cx| set_aside_leftovers(cx)).is_none());
    assert_eq!(file_names(&harness.recovery_dir()), vec!["a.json"]);
    assert_eq!(
        file_names(&data_dir(&harness).offered_dir()),
        Vec::<String>::new()
    );

    set_server_enabled(true, cx);
    std::fs::remove_file(recovery_file(&harness.recovery_dir(), "a")).unwrap();
    assert!(cx.update(|cx| set_aside_leftovers(cx)).is_none());
}
