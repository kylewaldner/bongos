//! Recovery files: when they are written and removed, that a reader never sees part of one, and
//! where they go.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::TestAppContext;
use util::path;

use crate::session_tests::{
    Harness, init_harness, open_editor, open_window, remove_active_tab, set_server_enabled,
};
use crate::{DataDir, RECOVERY_DEBOUNCE, RecoveryRecord, RecoveryStore};

/// The recovery files in `dir` by file name, or `None` when the directory does not exist. Panics
/// on a file that is not a whole record.
fn recovery_files(dir: &Path) -> Option<Vec<(String, RecoveryRecord)>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => panic!("reading {dir:?}: {error}"),
    };
    let mut files = entries
        .map(|entry| {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(
                name.ends_with(".json"),
                "only recovery files remain: {name}"
            );
            let contents = std::fs::read(entry.path()).unwrap();
            let record = serde_json::from_slice::<RecoveryRecord>(&contents)
                .unwrap_or_else(|error| panic!("{name} is a whole record: {error}"));
            (name, record)
        })
        .collect::<Vec<_>>();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Some(files)
}

/// The texts of the recovery files under the harness's data directory.
fn recovered_texts(harness: &Harness) -> Option<Vec<String>> {
    recovery_files(&harness.recovery_dir())
        .map(|files| files.into_iter().map(|(_, record)| record.text).collect())
}

fn advance(duration: Duration, cx: &mut TestAppContext) {
    cx.executor().advance_clock(duration);
    cx.run_until_parked();
}

fn edit(buffer: &gpui::Entity<language::Buffer>, text: &str, cx: &mut TestAppContext) {
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, text)], None, cx));
    cx.run_until_parked();
}

#[gpui::test]
async fn test_dirty_buffer_is_written_after_the_debounce(cx: &mut TestAppContext) {
    let (app_state, harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let window = open_window(&app_state, cx).await;
    let (_editor, buffer) = open_editor(&window, "a.txt", cx).await;

    // Nothing dirty: no file, not even the directory.
    advance(RECOVERY_DEBOUNCE * 2, cx);
    assert_eq!(recovery_files(&harness.recovery_dir()), None);

    // Each edit restarts the debounce.
    edit(&buffer, "x", cx);
    advance(Duration::from_millis(600), cx);
    edit(&buffer, "y", cx);
    advance(Duration::from_millis(600), cx);
    assert_eq!(recovery_files(&harness.recovery_dir()), None);

    advance(Duration::from_millis(400), cx);
    let files = recovery_files(&harness.recovery_dir()).expect("the first write makes the dir");
    assert_eq!(files.len(), 1);
    let record = &files[0].1;
    assert_eq!(record.path, Some(PathBuf::from(path!("/root/a.txt"))));
    assert_eq!(record.text, "yxalpha\nsecond\n");
    let saved_mtime = buffer.read_with(cx, |buffer, _| buffer.saved_mtime());
    assert!(saved_mtime.is_some());
    assert_eq!(record.base_mtime, saved_mtime);
}

#[gpui::test]
async fn test_saving_removes_the_recovery_file(cx: &mut TestAppContext) {
    let (app_state, harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let window = open_window(&app_state, cx).await;
    let (_editor, buffer) = open_editor(&window, "a.txt", cx).await;
    edit(&buffer, "x", cx);
    advance(RECOVERY_DEBOUNCE, cx);
    assert_eq!(
        recovered_texts(&harness),
        Some(vec!["xalpha\nsecond\n".into()])
    );

    let project = window
        .workspace
        .read_with(cx, |workspace, _| workspace.project().clone());
    project
        .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
        .await
        .unwrap();
    cx.run_until_parked();
    assert_eq!(recovered_texts(&harness), Some(Vec::new()));

    // A later debounce has nothing left to write.
    advance(RECOVERY_DEBOUNCE * 2, cx);
    assert_eq!(recovered_texts(&harness), Some(Vec::new()));
}

#[gpui::test]
async fn test_remove_deletes_the_recovery_file(cx: &mut TestAppContext) {
    let (app_state, harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let window = open_window(&app_state, cx).await;
    let (_editor, buffer) = open_editor(&window, "a.txt", cx).await;
    edit(&buffer, "x", cx);
    advance(RECOVERY_DEBOUNCE, cx);
    assert_eq!(
        recovered_texts(&harness),
        Some(vec!["xalpha\nsecond\n".into()])
    );

    let store = cx.update(|cx| RecoveryStore::global(cx).expect("init creates the store"));
    store.update(cx, |store, cx| store.remove(&buffer, cx));
    cx.run_until_parked();
    assert_eq!(recovered_texts(&harness), Some(Vec::new()));
}

#[gpui::test]
async fn test_a_failed_write_leaves_the_old_file_whole(cx: &mut TestAppContext) {
    let (app_state, harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let window = open_window(&app_state, cx).await;
    let (_editor, buffer) = open_editor(&window, "a.txt", cx).await;
    edit(&buffer, "1", cx);
    advance(RECOVERY_DEBOUNCE, cx);
    let old = vec!["1alpha\nsecond\n".to_string()];
    assert_eq!(recovered_texts(&harness), Some(old.clone()));

    // The next write stops between writing its temporary file and renaming it, as a crash
    // would. While the temporary file is complete, the recovery file still holds the old copy.
    let store = cx.update(|cx| RecoveryStore::global(cx).expect("init creates the store"));
    let dir = harness.recovery_dir();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hook: Arc<dyn Fn(&Path) -> std::io::Result<()> + Send + Sync> = {
        let seen = seen.clone();
        Arc::new(move |temp: &Path| {
            let record = serde_json::from_slice::<RecoveryRecord>(&std::fs::read(temp)?)
                .expect("the temporary file is complete before the rename");
            let mut texts = vec![record.text];
            for entry in std::fs::read_dir(&dir)? {
                let path = entry?.path();
                if path
                    .extension()
                    .is_some_and(|extension| extension == "json")
                {
                    let record = serde_json::from_slice::<RecoveryRecord>(&std::fs::read(path)?)
                        .expect("the recovery file stays whole");
                    texts.push(record.text);
                }
            }
            seen.lock().unwrap().push(texts);
            Err(std::io::Error::other("interrupted before the rename"))
        })
    };
    store.read_with(cx, |store, _| store.set_before_rename(Some(hook)));
    edit(&buffer, "2", cx);
    advance(RECOVERY_DEBOUNCE, cx);
    assert_eq!(
        *seen.lock().unwrap(),
        vec![vec!["21alpha\nsecond\n".to_string(), old[0].clone()]]
    );
    assert_eq!(recovered_texts(&harness), Some(old), "the old copy stays");

    // The failure is retried at the next edit.
    store.read_with(cx, |store, _| store.set_before_rename(None));
    edit(&buffer, "3", cx);
    advance(RECOVERY_DEBOUNCE, cx);
    assert_eq!(
        recovered_texts(&harness),
        Some(vec!["321alpha\nsecond\n".to_string()])
    );
}

#[gpui::test]
async fn test_each_instance_writes_under_its_own_data_dir(
    cx_a: &mut TestAppContext,
    cx_b: &mut TestAppContext,
) {
    assert_eq!(
        DataDir::App.recovery_dir(),
        paths::data_dir().join("recovery"),
        "the app's data dir follows a custom data dir override"
    );

    let (app_state_a, harness_a) = init_harness(cx_a).await;
    let (app_state_b, harness_b) = init_harness(cx_b).await;
    assert_ne!(harness_a.recovery_dir(), harness_b.recovery_dir());
    let mut open = Vec::new();
    for (app_state, text, cx) in [(&app_state_a, "a", &mut *cx_a), (&app_state_b, "b", cx_b)] {
        set_server_enabled(true, cx);
        let window = open_window(app_state, cx).await;
        let (editor, buffer) = open_editor(&window, "a.txt", cx).await;
        edit(&buffer, text, cx);
        advance(RECOVERY_DEBOUNCE, cx);
        open.push((window, editor));
    }
    assert_eq!(
        recovered_texts(&harness_a),
        Some(vec!["aalpha\nsecond\n".into()])
    );
    assert_eq!(
        recovered_texts(&harness_b),
        Some(vec!["balpha\nsecond\n".into()])
    );
}

#[gpui::test]
async fn test_quitting_writes_a_pending_buffer_at_once(cx: &mut TestAppContext) {
    let (app_state, harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let window = open_window(&app_state, cx).await;
    let (editor, buffer) = open_editor(&window, "a.txt", cx).await;
    edit(&buffer, "x", cx);
    drop(editor);
    remove_active_tab(&window, cx);
    advance(Duration::from_millis(100), cx);
    assert_eq!(recovered_texts(&harness), None);

    cx.quit();
    assert_eq!(
        recovered_texts(&harness),
        Some(vec!["xalpha\nsecond\n".into()])
    );
}

#[gpui::test]
async fn test_the_link_names_the_recovery_file_of_a_dirty_file(cx: &mut TestAppContext) {
    let (app_state, harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let window = open_window(&app_state, cx).await;
    let (_editor, buffer) = open_editor(&window, "a.txt", cx).await;
    let path = PathBuf::from(path!("/root/a.txt"));
    let key_for = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let store = RecoveryStore::global(cx).expect("the store");
            let link = super::recovery::Link(store.downgrade());
            bongos_buffers::restore::RecoveryLink::key_for(&link, &path, cx)
        })
    };
    assert_eq!(key_for(cx), None, "no recovery file holds a clean buffer");

    edit(&buffer, "x", cx);
    advance(RECOVERY_DEBOUNCE, cx);
    let key = key_for(cx).expect("the recovery file holds the text");
    assert_eq!(key, crate::recovery::path_key(&path));
    let files = recovery_files(&harness.recovery_dir()).expect("the file is written");
    assert_eq!(files[0].0, format!("{key}.json"));
}

#[test]
fn test_a_restored_text_is_not_offered_again() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let record = |text: &str| RecoveryRecord {
        path: Some(PathBuf::from("/root/a.txt")),
        text: text.to_string(),
        base_mtime: None,
        saved_at: std::time::SystemTime::UNIX_EPOCH,
    };
    let write = |name: &str, text: &str| {
        let contents = serde_json::to_vec(&record(text)).expect("a record serializes");
        std::fs::write(dir.path().join(name), contents).expect("written");
    };
    write("abc.json", "restored");
    write("abc-1.json", "restored");
    write("abc-2.json", "another edit");
    write("abcd.json", "restored");
    write("other.json", "restored");

    crate::recovery::drop_restored(dir.path(), "abc", "restored");

    let mut left = std::fs::read_dir(dir.path())
        .expect("the directory reads")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect::<Vec<_>>();
    left.sort();
    assert_eq!(
        left,
        vec!["abc-2.json", "abcd.json", "other.json"],
        "only the copies of the key holding the restored text go"
    );
}
