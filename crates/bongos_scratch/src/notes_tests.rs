//! Tests of open notes and their autosave, driven by the test executor's clock: a write after the
//! delay, no write for an unchanged text, the flushes, a failing store and blank new notes.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeZone as _, Utc};
use gpui::{BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use language::{Buffer, LanguageRegistry};
use settings::SettingsStore;
use tempfile::TempDir;
use workspace::AppState;

use crate::{NoteId, ScratchClock, ScratchDirs, ScratchNotes, ScratchNotesEvent, init_notes};

const DELAY: Duration = Duration::from_millis(1000);

pub(crate) struct FixedClock;

impl ScratchClock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 3, 4, 9, 30, 0).unwrap()
    }
}

pub(crate) struct Harness {
    pub(crate) notes: Entity<ScratchNotes>,
    pub(crate) dirs: ScratchDirs,
    events: Rc<RefCell<Vec<ScratchNotesEvent>>>,
    _dir: TempDir,
}

impl Harness {
    /// Notes written since the store loaded.
    fn writes(&self) -> usize {
        self.events
            .borrow()
            .iter()
            .filter(|event| **event == ScratchNotesEvent::NotesChanged)
            .count()
    }

    fn not_saved(&self) -> Vec<String> {
        self.events
            .borrow()
            .iter()
            .filter_map(|event| match event {
                ScratchNotesEvent::NotSaved { message, .. } => Some(message.to_string()),
                ScratchNotesEvent::NotesChanged | ScratchNotesEvent::Moved { .. } => None,
            })
            .collect()
    }

    fn file(&self, id: &NoteId) -> Option<String> {
        std::fs::read_to_string(self.dirs.note_path(id)).ok()
    }
}

/// Scratch notes on, over a fresh temp folder, with the store loaded.
pub(crate) fn init(cx: &mut TestAppContext) -> Harness {
    let dir = tempfile::tempdir().expect("a temp dir");
    let dirs = ScratchDirs::new(dir.path().join("scratch"));
    let notes = cx.update(|cx| {
        let _ = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        bongos_emacs::init(cx);
        bongos_minibuffer::init(cx);
        crate::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store
                .set_user_settings(r#"{ "scratch": { "enabled": true } }"#, cx)
                .result()
                .unwrap();
        });
        let languages = Arc::new(LanguageRegistry::test(cx.background_executor().clone()));
        init_notes(dirs.clone(), Arc::new(FixedClock), languages, cx)
    });
    cx.run_until_parked();
    let events = Rc::new(RefCell::new(Vec::new()));
    let sink = events.clone();
    cx.update(|cx| {
        cx.subscribe(&notes, move |_, event, _| {
            sink.borrow_mut().push(event.clone())
        })
        .detach()
    });
    Harness {
        notes,
        dirs,
        events,
        _dir: dir,
    }
}

pub(crate) async fn open_new(
    harness: &Harness,
    cx: &mut TestAppContext,
) -> (NoteId, Entity<Buffer>) {
    let id = harness.notes.update(cx, |notes, cx| notes.new_note(cx));
    let buffer = harness
        .notes
        .update(cx, |notes, cx| notes.open_buffer(id.clone(), cx))
        .await
        .expect("a new note opens");
    (id, buffer)
}

fn type_text(buffer: &Entity<Buffer>, text: &str, cx: &mut TestAppContext) {
    buffer.update(cx, |buffer, cx| {
        let end = buffer.len();
        buffer.edit([(end..end, text)], None, cx);
    });
}

fn advance(duration: Duration, cx: &mut TestAppContext) {
    cx.executor().advance_clock(duration);
    cx.run_until_parked();
}

#[gpui::test]
async fn edits_give_one_write_after_the_delay(cx: &mut TestAppContext) {
    let harness = init(cx);
    let (id, buffer) = open_new(&harness, cx).await;
    for text in ["Shop", "ping", " list"] {
        type_text(&buffer, text, cx);
        advance(Duration::from_millis(100), cx);
    }
    // The last edit was 100 ms ago; the write is due a delay after it.
    advance(DELAY - Duration::from_millis(101), cx);
    assert_eq!(
        harness.file(&id),
        None,
        "nothing is written before the delay"
    );
    assert_eq!(harness.writes(), 0);

    advance(Duration::from_millis(1), cx);
    assert_eq!(harness.file(&id).as_deref(), Some("Shopping list"));
    assert_eq!(harness.writes(), 1);

    advance(DELAY * 5, cx);
    assert_eq!(harness.writes(), 1, "one write for the burst of edits");
    assert!(!harness.notes.read_with(cx, |notes, _| notes.pending(&id)));
}

#[gpui::test]
async fn an_unchanged_snapshot_is_not_written(cx: &mut TestAppContext) {
    let harness = init(cx);
    let (id, buffer) = open_new(&harness, cx).await;
    type_text(&buffer, "groceries", cx);
    advance(DELAY, cx);
    assert_eq!(harness.writes(), 1);
    let path = harness.dirs.note_path(&id);
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();

    // Typing a character and deleting it leaves the text as written.
    type_text(&buffer, "!", cx);
    buffer.update(cx, |buffer, cx| {
        let end = buffer.len();
        buffer.edit([(end - 1..end, "")], None, cx);
    });
    advance(DELAY * 3, cx);
    assert_eq!(harness.writes(), 1, "the same text is not written again");
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        modified
    );
    assert_eq!(harness.file(&id).as_deref(), Some("groceries"));
    assert!(!harness.notes.read_with(cx, |notes, _| notes.pending(&id)));
}

#[gpui::test]
async fn quit_and_window_deactivation_flush(cx: &mut TestAppContext) {
    let harness = init(cx);
    let window = cx.add_window(|_, _| gpui::Empty);
    let mut window_cx = VisualTestContext::from_window(window.into(), cx);
    let notes = harness.notes.clone();
    window_cx.update(|window, cx| {
        window.activate_window();
        notes.update(cx, |notes, cx| notes.observe_window(window, cx));
    });
    window_cx.run_until_parked();
    let (id, buffer) = open_new(&harness, cx).await;

    type_text(&buffer, "first", cx);
    cx.run_until_parked();
    assert_eq!(harness.file(&id), None);
    window_cx.deactivate_window();
    assert_eq!(
        harness.file(&id).as_deref(),
        Some("first"),
        "deactivating the window writes at once"
    );

    type_text(&buffer, " and second", cx);
    cx.run_until_parked();
    assert_eq!(harness.file(&id).as_deref(), Some("first"));
    cx.update(|cx| cx.shutdown());
    assert_eq!(
        harness.file(&id).as_deref(),
        Some("first and second"),
        "quitting writes at once"
    );
}

#[gpui::test]
async fn the_last_release_flushes_then_drops_the_buffer(cx: &mut TestAppContext) {
    let harness = init(cx);
    let (id, first) = open_new(&harness, cx).await;
    let second = harness
        .notes
        .update(cx, |notes, cx| notes.open_buffer(id.clone(), cx))
        .await
        .unwrap();
    assert_eq!(
        first.entity_id(),
        second.entity_id(),
        "views share one buffer"
    );

    type_text(&second, "shared", cx);
    assert_eq!(
        first.read_with(cx, |buffer, _| buffer.text()),
        "shared",
        "both views see the edit"
    );
    harness.notes.update(cx, |notes, cx| notes.release(&id, cx));
    cx.run_until_parked();
    assert_eq!(harness.file(&id), None, "one view remains, nothing flushes");
    assert!(harness.notes.read_with(cx, |notes, _| notes.is_open(&id)));

    harness.notes.update(cx, |notes, cx| notes.release(&id, cx));
    cx.run_until_parked();
    assert_eq!(harness.file(&id).as_deref(), Some("shared"));
    assert!(!harness.notes.read_with(cx, |notes, _| notes.is_open(&id)));
    let weak = first.downgrade();
    drop(first);
    drop(second);
    cx.run_until_parked();
    assert!(weak.upgrade().is_none(), "the buffer is dropped");
}

#[gpui::test]
async fn a_failing_store_keeps_the_text_and_retries(cx: &mut TestAppContext) {
    let harness = init(cx);
    let (id, buffer) = open_new(&harness, cx).await;
    harness
        .notes
        .read_with(cx, |notes, _| notes.fail_writes(Some("disk full")));

    type_text(&buffer, "keep me", cx);
    advance(DELAY, cx);
    assert_eq!(harness.file(&id), None);
    assert_eq!(
        harness.not_saved(),
        vec!["Scratch note not saved: disk full".to_string()]
    );
    assert!(harness.notes.read_with(cx, |notes, _| notes.pending(&id)));

    advance(DELAY, cx);
    assert_eq!(harness.not_saved().len(), 1, "a failure streak echoes once");
    assert_eq!(buffer.read_with(cx, |buffer, _| buffer.text()), "keep me");

    harness
        .notes
        .read_with(cx, |notes, _| notes.fail_writes(None));
    advance(DELAY, cx);
    assert_eq!(
        harness.file(&id).as_deref(),
        Some("keep me"),
        "the retry writes the kept text"
    );
    assert!(!harness.notes.read_with(cx, |notes, _| notes.pending(&id)));
    assert_eq!(harness.not_saved().len(), 1);
}

#[gpui::test]
async fn a_whitespace_only_new_note_writes_nothing(cx: &mut TestAppContext) {
    let harness = init(cx);
    let (id, buffer) = open_new(&harness, cx).await;
    type_text(&buffer, "  \n\t \n", cx);
    advance(DELAY * 3, cx);
    assert_eq!(harness.file(&id), None);

    harness.notes.update(cx, |notes, cx| notes.release(&id, cx));
    cx.run_until_parked();
    assert_eq!(harness.file(&id), None);
    assert_eq!(harness.writes(), 0);
    assert!(!harness.notes.read_with(cx, |notes, _| notes.is_open(&id)));
    let index = std::fs::read_to_string(harness.dirs.index_path()).unwrap();
    assert!(!index.contains(id.as_str()), "no index entry: {index}");
}

/// Writes `text` as the note's file and returns once it is on disk.
fn written(
    harness: &Harness,
    id: &NoteId,
    buffer: &Entity<Buffer>,
    text: &str,
    cx: &mut TestAppContext,
) {
    type_text(buffer, text, cx);
    advance(DELAY, cx);
    assert_eq!(harness.file(id).as_deref(), Some(text));
}

fn clear(buffer: &Entity<Buffer>, cx: &mut gpui::App) {
    buffer.update(cx, |buffer, cx| {
        let end = buffer.len();
        buffer.edit([(0..end, "")], None, cx);
    });
}

fn index_has(harness: &Harness, id: &NoteId) -> bool {
    std::fs::read_to_string(harness.dirs.index_path())
        .unwrap()
        .contains(id.as_str())
}

#[gpui::test]
async fn a_release_during_a_write_removes_the_note_after_it(cx: &mut TestAppContext) {
    let harness = init(cx);
    let (id, buffer) = open_new(&harness, cx).await;
    written(&harness, &id, &buffer, "first", cx);

    type_text(&buffer, " and more", cx);
    harness.notes.update(cx, |notes, cx| {
        // The write of the new text is in flight when the emptied note is released.
        notes.flush(&id, cx);
        clear(&buffer, cx);
        notes.release(&id, cx);
    });
    assert!(
        harness.notes.read_with(cx, |notes, _| notes.is_open(&id)),
        "the removal waits for the write"
    );
    cx.run_until_parked();
    assert_eq!(
        harness.file(&id),
        None,
        "the file is removed after the write"
    );
    assert!(!index_has(&harness, &id), "the entry is removed");
    assert!(!harness.notes.read_with(cx, |notes, _| notes.is_open(&id)));
    assert!(harness.not_saved().is_empty());
}

#[gpui::test]
async fn a_note_reopened_during_its_removal_stays_open_and_writes_again(cx: &mut TestAppContext) {
    let harness = init(cx);
    let (id, buffer) = open_new(&harness, cx).await;
    written(&harness, &id, &buffer, "old text", cx);

    let reopened = harness.notes.update(cx, |notes, cx| {
        clear(&buffer, cx);
        notes.release(&id, cx);
        notes.open_buffer(id.clone(), cx)
    });
    let reopened = reopened.await.expect("the note reopens");
    assert_eq!(
        reopened.entity_id(),
        buffer.entity_id(),
        "the buffer is kept"
    );
    cx.run_until_parked();
    assert!(harness.notes.read_with(cx, |notes, _| notes.is_open(&id)));
    assert!(harness.not_saved().is_empty());

    written(&harness, &id, &reopened, "new text", cx);
    assert!(index_has(&harness, &id), "the written note has an entry");
}

#[gpui::test]
async fn a_removal_whose_index_save_fails_still_removes_the_note(cx: &mut TestAppContext) {
    let harness = init(cx);
    let (id, buffer) = open_new(&harness, cx).await;
    written(&harness, &id, &buffer, "doomed", cx);

    // The index can no longer be replaced: a folder with something in it stands in its place.
    let index = harness.dirs.index_path();
    std::fs::remove_file(&index).unwrap();
    std::fs::create_dir(&index).unwrap();
    std::fs::write(index.join("keep"), "").unwrap();

    cx.update(|cx| clear(&buffer, cx));
    cx.run_until_parked();
    harness.notes.update(cx, |notes, cx| notes.release(&id, cx));
    cx.run_until_parked();
    assert_eq!(harness.file(&id), None, "the file is removed");
    assert!(
        harness.not_saved().is_empty(),
        "a removed note is not reported as kept"
    );
    assert!(!harness.notes.read_with(cx, |notes, _| notes.is_open(&id)));
}
