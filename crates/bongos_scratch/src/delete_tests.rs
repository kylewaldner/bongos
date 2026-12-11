//! Tests of `scratch: delete`: the question, what `no` and a cancel keep, what `yes` removes in
//! every window, and the writes that race it: a pending autosave, a write waiting on the store
//! mutex and a note moved to a new id by a refused write.

use std::sync::{Arc, mpsc};
use std::time::Duration;

use bongos_minibuffer::SessionView;
use bongos_scratch_model::{NoteStore, WriteOutcome};
use chrono::{DateTime, Duration as Days, Utc};
use gpui::{BorrowAppContext as _, Entity, TestAppContext, VisualTestContext, WindowHandle};
use parking_lot::Mutex;
use project::Project;
use settings::SettingsStore;
use workspace::{MultiWorkspace, Workspace};
use zed_actions::minibuffer;

use crate::note_view_tests::{DELAY, Env, TestClock, at};
use crate::notes::Saved;
use crate::{
    BEING_DELETED_MESSAGE, CONFLICT_COPY_MESSAGE, DELETE_HOST, DELETED_MESSAGE, NO_NOTE_MESSAGE,
    NOT_DELETED_PREFIX, NoteId, NoteView, ScratchClock, ScratchListView, ScratchNotesEvent,
    UNTITLED_NOTE, delete_prompt, note_tab, scratch, scratch_list,
};

/// The note tab setup, with the delete question routed to the minibuffer strip.
async fn setup(cx: &mut TestAppContext) -> Env {
    let mut env = crate::note_view_tests::setup(cx).await;
    env.cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                let mut hosts = minibuffer.enabled_for.clone().unwrap_or_default();
                hosts.extend([DELETE_HOST.to_string(), "messages".to_string()]);
                minibuffer.enabled_for = Some(hosts);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
    });
    env.cx.run_until_parked();
    env
}

/// How long a test waits for its write thread before failing instead of hanging.
const HANG_GUARD: Duration = Duration::from_secs(60);

fn later(hours: i64) -> DateTime<Utc> {
    at(9) + Days::hours(hours)
}

/// A new note with `text`, written.
fn written_note(env: &mut Env, text: &str) -> (Entity<NoteView>, NoteId) {
    let view = env.new_note();
    let id = env.id(&view);
    env.type_text(&view, text);
    env.advance(DELAY);
    assert_eq!(env.file(&id).as_deref(), Some(text));
    (view, id)
}

/// Another process reads note `id` and writes `text` over it at `now`.
fn write_from_other_process(env: &Env, id: &NoteId, text: &str, now: DateTime<Utc>) {
    let clock: Arc<dyn ScratchClock> = Arc::new(TestClock(Mutex::new(now)));
    let (mut store, _) =
        NoteStore::open(env.dirs.clone(), clock, &[]).expect("the other store opens");
    let (_, print) = store.read_note(id).expect("the note has a file");
    let outcome = store
        .write_note(id, text, now, Some(&print), None)
        .expect("the other process writes");
    assert!(matches!(outcome, WriteOutcome::Written(_)), "{outcome:?}");
}

/// The names of the note files in the folder, sorted.
fn note_files(env: &Env) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(&env.dirs.root) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".md"))
        .collect();
    names.sort();
    names
}

/// The open question's prompt, if one is open.
fn prompt(env: &mut Env) -> Option<String> {
    env.cx.read(|cx| {
        let view = env.workspace.read(cx).active_modal::<SessionView>(cx)?;
        Some(view.read(cx).prompt_text().to_string())
    })
}

/// Runs `scratch: delete` and returns the question it asked.
fn ask(env: &mut Env) -> Option<String> {
    env.cx.dispatch_action(scratch::Delete);
    env.cx.run_until_parked();
    prompt(env)
}

/// Types `text` into the open question and confirms it.
fn answer(env: &mut Env, text: &str) {
    env.cx.simulate_input(text);
    env.cx.dispatch_action(minibuffer::Confirm);
    env.cx.run_until_parked();
}

/// Runs `scratch: list` and returns the list.
fn list(env: &mut Env) -> Entity<ScratchListView> {
    env.cx.dispatch_action(scratch::List);
    env.cx.run_until_parked();
    env.cx
        .read(|cx| {
            env.workspace
                .read(cx)
                .active_item(cx)?
                .downcast::<ScratchListView>()
        })
        .expect("the active item is the list")
}

fn row_ids(env: &mut Env, list: &Entity<ScratchListView>) -> Vec<NoteId> {
    env.cx.read(|cx| {
        list.read(cx)
            .model()
            .expect("the list is loaded")
            .rows
            .iter()
            .map(|row| row.id.clone())
            .collect()
    })
}

/// Whether `workspace`'s active pane has a tab of note `id`.
fn has_tab(workspace: &Entity<Workspace>, id: &NoteId, cx: &mut VisualTestContext) -> bool {
    cx.read(|cx| {
        let pane = workspace.read(cx).active_pane().clone();
        note_tab(&pane, id, cx).is_some()
    })
}

fn is_deleted(env: &mut Env, id: &NoteId) -> bool {
    env.notes
        .read_with(&env.cx, |notes, _| notes.is_deleted(id))
}

#[gpui::test]
async fn no_keeps_the_file_the_entry_and_the_tab(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let (_, id) = written_note(&mut env, "groceries");
    assert!(ask(&mut env).is_some(), "the question is open");
    answer(&mut env, "no");

    assert_eq!(prompt(&mut env), None, "no answers the question");
    assert_eq!(env.file(&id).as_deref(), Some("groceries"));
    assert!(env.entry(&id).is_some());
    assert!(has_tab(&env.workspace.clone(), &id, &mut env.cx));
    assert!(env.is_open(&id));
    assert!(!is_deleted(&mut env, &id));
}

#[gpui::test]
async fn cancelling_keeps_everything(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let (view, id) = written_note(&mut env, "errands");
    assert!(ask(&mut env).is_some());
    env.cx.dispatch_action(minibuffer::Cancel);
    env.cx.run_until_parked();

    assert_eq!(prompt(&mut env), None, "C-g closes the question");
    assert_eq!(env.file(&id).as_deref(), Some("errands"));
    assert!(env.entry(&id).is_some());
    assert!(has_tab(&env.workspace.clone(), &id, &mut env.cx));
    assert!(!is_deleted(&mut env, &id));
    // The note goes on saving.
    env.type_text(&view, " more");
    env.advance(DELAY);
    assert_eq!(env.file(&id).as_deref(), Some("errands more"));
}

#[gpui::test]
async fn yes_removes_the_file_entry_row_and_the_tab_in_every_window(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let (_, id) = written_note(&mut env, "shared note");

    let mut app = env.cx.cx.clone();
    let app_state = env
        .workspace
        .read_with(&env.cx, |workspace, _| workspace.app_state().clone());
    let project = Project::test(app_state.fs.clone(), [], &mut app).await;
    let window: WindowHandle<MultiWorkspace> =
        app.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let second = window
        .read_with(&app, |multi_workspace, _| {
            multi_workspace.workspace().clone()
        })
        .expect("the window holds a workspace");
    let mut second_cx = VisualTestContext::from_window(window.into(), &app);
    let opening = second.update_in(&mut second_cx, |workspace, window, cx| {
        crate::register(workspace);
        let pane = workspace.active_pane().clone();
        crate::open_note(workspace, pane, id.clone(), window, cx)
    });
    second_cx.run_until_parked();
    opening.await.expect("the note opens in the second window");
    assert!(has_tab(&second, &id, &mut second_cx));

    let list = list(&mut env);
    assert_eq!(row_ids(&mut env, &list), vec![id.clone()]);
    assert_eq!(ask(&mut env), Some(delete_prompt("shared note")));
    answer(&mut env, "yes");

    assert_eq!(env.file(&id), None);
    assert_eq!(env.entry(&id), None);
    assert!(note_files(&env).is_empty());
    assert!(row_ids(&mut env, &list).is_empty(), "the row is gone");
    assert!(
        !has_tab(&second, &id, &mut second_cx),
        "the second window's tab"
    );
    assert!(!has_tab(&env.workspace.clone(), &id, &mut env.cx));
    assert!(!env.is_open(&id), "the buffer is dropped");
}

#[gpui::test]
async fn a_pending_autosave_after_yes_writes_nothing_back(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let (view, id) = written_note(&mut env, "first");
    env.type_text(&view, " unsaved");
    drop(view);
    assert!(env.notes.read_with(&env.cx, |notes, _| notes.pending(&id)));
    assert!(ask(&mut env).is_some());
    answer(&mut env, "yes");
    env.advance(DELAY * 3);

    assert_eq!(env.file(&id), None);
    assert_eq!(env.entry(&id), None);
    assert!(note_files(&env).is_empty(), "{:?}", note_files(&env));
    assert!(!env.is_open(&id));
}

/// Runs `scratch: delete`'s yes on note `id` as the question's answer does: the tab's id is
/// resolved now, and the note is marked deleted at once, without taking the store mutex.
fn yes_lands(env: &mut Env, id: &NoteId) {
    env.notes.update(&mut env.cx, |notes, cx| {
        let id = notes.current_id(id);
        notes.delete_note(id, cx).detach();
    });
}

#[gpui::test]
async fn a_write_waiting_on_the_store_when_yes_lands_writes_nothing(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let (view, id) = written_note(&mut env, "draft");
    env.type_text(&view, " second");
    drop(view);

    // The autosave write starts, and runs on a thread of its own.
    let write = env.notes.update(&mut env.cx, |notes, cx| {
        notes.start_write_elsewhere(&id, cx)
    });
    let store = env.notes.read_with(&env.cx, |notes, _| notes.store_mutex());
    let held = store.lock();
    let (reached_lock, lock_reached) = mpsc::channel();
    let writer = std::thread::spawn(move || {
        crate::notes::before_store_lock(move || {
            reached_lock.send(()).expect("the test is waiting");
        });
        write()
    });
    // The write has made its text and digest and is at the store mutex, which the test holds:
    // anything it checks before taking the lock is already checked.
    lock_reached
        .recv_timeout(HANG_GUARD)
        .expect("the write reaches the store mutex");
    yes_lands(&mut env, &id);
    assert!(
        is_deleted(&mut env, &id),
        "yes marks the note while the write waits"
    );
    drop(held);
    let result = writer.join().expect("the write thread finishes");
    assert!(matches!(result, Ok(Saved::Deleted)), "{result:?}");
    env.notes
        .update(&mut env.cx, |notes, cx| notes.finish_write(&id, result, cx));
    env.cx.run_until_parked();
    env.advance(DELAY * 3);

    assert_eq!(env.file(&id), None);
    assert_eq!(env.entry(&id), None);
    assert!(note_files(&env).is_empty(), "no conflict copy");
    assert!(
        !env.events
            .borrow()
            .iter()
            .any(|event| matches!(event, ScratchNotesEvent::Moved { .. })),
        "no conflict"
    );
    assert!(
        !env.echoed()
            .iter()
            .any(|line| line == CONFLICT_COPY_MESSAGE)
    );
}

#[gpui::test]
async fn a_refused_write_finishing_after_yes_makes_no_copy(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let (view, id) = written_note(&mut env, "mine");
    write_from_other_process(&env, &id, "theirs", later(1));
    env.type_text(&view, " also");
    drop(view);

    // The write runs and is refused because the file changed; its continuation on the main
    // thread is queued when the yes lands.
    let write = env.notes.update(&mut env.cx, |notes, cx| {
        notes.start_write_elsewhere(&id, cx)
    });
    let result = write();
    assert!(matches!(result, Ok(Saved::Conflict)), "{result:?}");
    let finish_id = id.clone();
    env.notes.update(&mut env.cx, |_, cx| {
        cx.spawn(async move |notes, cx| {
            notes
                .update(cx, |notes, cx| notes.finish_write(&finish_id, result, cx))
                .ok();
        })
        .detach();
    });
    yes_lands(&mut env, &id);
    env.cx.run_until_parked();
    env.advance(DELAY * 3);

    assert!(note_files(&env).is_empty(), "{:?}", note_files(&env));
    assert_eq!(env.entry(&id), None);
    assert!(
        !env.events
            .borrow()
            .iter()
            .any(|event| matches!(event, ScratchNotesEvent::Moved { .. })),
        "no conflict copy"
    );
    assert!(
        !env.echoed()
            .iter()
            .any(|line| line == CONFLICT_COPY_MESSAGE)
    );
    assert!(!has_tab(&env.workspace.clone(), &id, &mut env.cx));
    assert!(!env.is_open(&id));
}

#[gpui::test]
async fn a_note_being_deleted_does_not_open(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    // A note whose tab is open, and one whose tab is closed and buffer dropped.
    let (open_view, open_id) = written_note(&mut env, "open tab");
    drop(open_view);
    let (closed_view, closed_id) = written_note(&mut env, "closed tab");
    env.close(closed_view).await;
    assert!(!env.is_open(&closed_id));

    // Enter on the list row of the closed note, after the yes but before the list redraws.
    let list = list(&mut env);
    let ids = row_ids(&mut env, &list);
    let row = ids
        .iter()
        .position(|row| *row == closed_id)
        .expect("the note is listed");
    for _ in 0..row {
        env.cx.dispatch_action(menu::SelectNext);
    }
    env.cx.run_until_parked();
    yes_lands(&mut env, &closed_id);
    env.cx.dispatch_action(scratch_list::Open);
    // And the open tab's note is asked for again after its yes.
    yes_lands(&mut env, &open_id);
    let reopening = env.notes.update(&mut env.cx, |notes, cx| {
        notes.open_buffer(open_id.clone(), cx)
    });
    env.cx.run_until_parked();

    let error = reopening.await.expect_err("the open tab's note is refused");
    assert_eq!(error.to_string(), BEING_DELETED_MESSAGE);
    assert!(
        env.echoed()
            .iter()
            .any(|line| line == BEING_DELETED_MESSAGE),
        "{:?}",
        env.echoed()
    );
    assert!(note_files(&env).is_empty(), "{:?}", note_files(&env));
    for id in [&open_id, &closed_id] {
        assert!(!has_tab(&env.workspace.clone(), id, &mut env.cx));
        assert!(!env.is_open(id));
    }

    // Once deleted, the id opens again as an empty note that saves.
    let opening = env
        .workspace
        .update_in(&mut env.cx, |workspace, window, cx| {
            let pane = workspace.active_pane().clone();
            crate::open_note(workspace, pane, closed_id.clone(), window, cx)
        });
    env.cx.run_until_parked();
    let view = opening.await.expect("the deleted note's id opens again");
    assert_eq!(env.text(&view), "");
    env.type_text(&view, "again");
    env.advance(DELAY);
    assert_eq!(env.file(&closed_id).as_deref(), Some("again"));
}

#[gpui::test]
async fn a_failed_deletion_saves_the_edits_not_saved_yet(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let (view, id) = written_note(&mut env, "first");
    env.type_text(&view, " unsaved");
    drop(view);
    assert!(env.notes.read_with(&env.cx, |notes, _| notes.pending(&id)));
    env.notes
        .read_with(&env.cx, |notes, _| notes.fail_deletes(Some("disk is full")));
    assert!(ask(&mut env).is_some());
    answer(&mut env, "yes");

    let expected = format!("{NOT_DELETED_PREFIX}disk is full");
    assert!(env.echoed().contains(&expected), "{:?}", env.echoed());
    assert_eq!(env.file(&id).as_deref(), Some("first unsaved"));
    assert!(env.entry(&id).is_some());
    assert!(!is_deleted(&mut env, &id));
    assert!(!has_tab(&env.workspace.clone(), &id, &mut env.cx));
    assert!(!env.is_open(&id), "the buffer is dropped once saved");
}

#[gpui::test]
async fn deleting_a_moved_note_from_its_tab_removes_the_copy_only(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let (view, id) = written_note(&mut env, "plans");
    assert_eq!(ask(&mut env), Some(delete_prompt("plans")));

    // While the question is open, another process writes the note and this one's write of
    // the tab is refused: the tab moves to a copy.
    write_from_other_process(&env, &id, "other plans", later(1));
    let buffer = env.buffer(&view);
    buffer.update(&mut env.cx, |buffer, cx| {
        let end = buffer.len();
        buffer.edit([(end..end, " and more")], None, cx);
    });
    env.advance(DELAY);
    let copy = env.id(&view);
    assert_ne!(copy, id, "the tab moved to the copy");
    assert_eq!(env.file(&copy).as_deref(), Some("plans and more"));
    drop(view);

    answer(&mut env, "yes");
    assert_eq!(env.file(&copy), None, "the copy is deleted");
    assert_eq!(env.entry(&copy), None);
    assert_eq!(
        env.file(&id).as_deref(),
        Some("other plans"),
        "the other process's note stays"
    );
    assert!(env.entry(&id).is_some());
    assert!(!has_tab(&env.workspace.clone(), &copy, &mut env.cx));
    assert!(!env.is_open(&copy));
}

#[gpui::test]
async fn a_list_row_of_a_moved_note_deletes_that_file_not_the_copy(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let (view, id) = written_note(&mut env, "mine");
    write_from_other_process(&env, &id, "theirs", later(1));
    env.type_text(&view, " also");
    env.advance(DELAY);
    let copy = env.id(&view);
    assert_ne!(copy, id);

    let list = list(&mut env);
    let ids = row_ids(&mut env, &list);
    let row = ids
        .iter()
        .position(|row| *row == id)
        .expect("the old note is listed");
    for _ in 0..row {
        env.cx.dispatch_action(menu::SelectNext);
    }
    env.cx.run_until_parked();
    assert_eq!(
        env.cx.read(|cx| list.read(cx).current_id()),
        Some(id.clone())
    );
    assert!(ask(&mut env).is_some());
    answer(&mut env, "yes");

    assert_eq!(env.file(&id), None, "the row's file is deleted");
    assert_eq!(env.entry(&id), None);
    assert_eq!(
        env.file(&copy).as_deref(),
        Some("mine also"),
        "the copy stays"
    );
    assert!(env.entry(&copy).is_some());
    assert!(has_tab(&env.workspace.clone(), &copy, &mut env.cx));
    assert_eq!(row_ids(&mut env, &list), vec![copy]);
}

#[gpui::test]
async fn a_never_written_note_just_closes_its_tab(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let view = env.new_note();
    let id = env.id(&view);
    drop(view);
    let index = std::fs::read(env.dirs.index_path()).ok();
    assert_eq!(ask(&mut env), Some(delete_prompt(UNTITLED_NOTE)));
    answer(&mut env, "yes");

    assert!(!has_tab(&env.workspace.clone(), &id, &mut env.cx));
    assert!(!env.is_open(&id));
    assert_eq!(env.file(&id), None);
    assert!(note_files(&env).is_empty());
    assert_eq!(
        std::fs::read(env.dirs.index_path()).ok(),
        index,
        "the index is untouched"
    );
    assert!(
        !env.events
            .borrow()
            .iter()
            .any(|event| matches!(event, ScratchNotesEvent::NotSaved { .. }))
    );
}

#[gpui::test]
async fn a_failed_removal_echoes_and_keeps_the_file_and_entry(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let (_, id) = written_note(&mut env, "keep me");
    env.notes
        .read_with(&env.cx, |notes, _| notes.fail_deletes(Some("disk is full")));
    assert!(ask(&mut env).is_some());
    answer(&mut env, "yes");

    let expected = format!("{NOT_DELETED_PREFIX}disk is full");
    assert!(env.echoed().contains(&expected), "{:?}", env.echoed());
    assert_eq!(env.file(&id).as_deref(), Some("keep me"));
    assert!(env.entry(&id).is_some());
    assert!(!is_deleted(&mut env, &id), "the note can be saved again");
    // The tabs closed before the removal was tried; the note opens again from the list.
    assert!(!has_tab(&env.workspace.clone(), &id, &mut env.cx));

    env.notes
        .read_with(&env.cx, |notes, _| notes.fail_deletes(None));
    let list = list(&mut env);
    assert_eq!(row_ids(&mut env, &list), vec![id.clone()]);
    env.cx.dispatch_action(scratch_list::Open);
    env.cx.run_until_parked();
    let view = env.active_note().expect("the note opens again");
    assert_eq!(env.text(&view), "keep me");
    env.type_text(&view, " still");
    env.advance(DELAY);
    let text = env.text(&view);
    assert!(
        text.contains("still") && text.contains("keep me"),
        "{text:?}"
    );
    assert_eq!(env.file(&id), Some(text), "the note saves again");
}

#[gpui::test]
async fn the_question_names_the_notes_title(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    written_note(&mut env, "# Shopping list\nmilk");
    let expected = "Delete note \"Shopping list\"? (yes or no) ";
    assert_eq!(delete_prompt("Shopping list"), expected);
    assert_eq!(ask(&mut env).as_deref(), Some(expected), "from the tab");
    env.cx.dispatch_action(minibuffer::Cancel);
    env.cx.run_until_parked();

    list(&mut env);
    assert_eq!(ask(&mut env).as_deref(), Some(expected), "from the list");
    env.cx.dispatch_action(minibuffer::Cancel);
    env.cx.run_until_parked();
}

#[gpui::test]
async fn with_no_note_here_delete_says_so(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    assert_eq!(ask(&mut env), None, "no tab: no question");
    assert_eq!(
        env.echoed().first().map(String::as_str),
        Some(NO_NOTE_MESSAGE)
    );

    let list = list(&mut env);
    assert!(row_ids(&mut env, &list).is_empty());
    assert_eq!(ask(&mut env), None, "an empty list: no question");
    assert_eq!(
        env.echoed().first().map(String::as_str),
        Some(NO_NOTE_MESSAGE)
    );
    assert_eq!(NO_NOTE_MESSAGE, "No scratch note here.");
}

#[test]
fn an_entry_left_without_its_file_is_dropped_at_the_next_open() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let dirs = crate::ScratchDirs::new(dir.path().join("scratch"));
    let clock: Arc<dyn ScratchClock> = Arc::new(TestClock(Mutex::new(at(9))));
    let id = NoteId::parse("20260304-090000-dddd").expect("an id");
    {
        let (mut store, _) = NoteStore::open(dirs.clone(), clock.clone(), &[]).expect("it opens");
        store
            .write_note(&id, "gone", at(9), None, None)
            .expect("it writes");
    }
    // A crash between the file's removal and the entry's.
    std::fs::remove_file(dirs.note_path(&id)).expect("the file is removed");
    let (store, _) = NoteStore::open(dirs, clock, &[]).expect("it opens again");
    assert!(store.fingerprint(&id).is_none());
    assert!(store.notes().is_empty());
}

#[gpui::test]
async fn a_second_delete_of_a_note_being_deleted_does_nothing(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let (view, id) = written_note(&mut env, "keep me");
    drop(view);
    env.notes
        .read_with(&env.cx, |notes, _| notes.fail_deletes(Some("disk is full")));

    yes_lands(&mut env, &id);
    let again = env
        .notes
        .update(&mut env.cx, |notes, _| notes.mark_deleted_only(&id));
    assert!(!again, "a deletion that is running is not started again");
    yes_lands(&mut env, &id);
    env.cx.run_until_parked();

    let expected = format!("{NOT_DELETED_PREFIX}disk is full");
    let failures = env
        .echoed()
        .iter()
        .filter(|line| **line == expected)
        .count();
    assert_eq!(failures, 1, "{:?}", env.echoed());
    assert_eq!(env.file(&id).as_deref(), Some("keep me"));
    assert!(env.entry(&id).is_some());
    assert!(
        !is_deleted(&mut env, &id),
        "the failed deletion left no mark"
    );
}

#[gpui::test]
async fn a_stale_view_of_a_deleted_note_is_refused_as_deleted_not_as_being_deleted(
    cx: &mut TestAppContext,
) {
    let mut env = setup(cx).await;
    let (view, id) = written_note(&mut env, "gone soon");
    drop(view);
    // A view the deletion cannot close, as a note in a dock pane is.
    let opening = env
        .notes
        .update(&mut env.cx, |notes, cx| notes.open_buffer(id.clone(), cx));
    env.cx.run_until_parked();
    let stale = opening.await.expect("the note opens");

    yes_lands(&mut env, &id);
    env.cx.run_until_parked();
    env.advance(DELAY * 3);
    assert_eq!(env.file(&id), None);
    assert_eq!(env.entry(&id), None);

    let reopening = env
        .notes
        .update(&mut env.cx, |notes, cx| notes.open_buffer(id.clone(), cx));
    env.cx.run_until_parked();
    let error = reopening.await.expect_err("the deleted note is refused");
    assert_eq!(error.to_string(), DELETED_MESSAGE);
    assert_ne!(DELETED_MESSAGE, BEING_DELETED_MESSAGE);

    // Typing into the stale view writes nothing, at quit either.
    stale.update(&mut env.cx, |buffer, cx| {
        buffer.edit([(0..0, "back ")], None, cx)
    });
    env.cx.run_until_parked();
    env.cx.cx.update(|cx| cx.shutdown());
    assert_eq!(env.file(&id), None, "a deleted note is not written again");
    assert!(note_files(&env).is_empty(), "{:?}", note_files(&env));

    // Once the last view is gone, the id opens again as an empty note.
    env.notes
        .update(&mut env.cx, |notes, cx| notes.release(&id, cx));
    assert!(!env.is_open(&id));
}

#[gpui::test]
async fn quitting_during_a_deletion_saves_the_edits_not_saved_yet(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let (view, id) = written_note(&mut env, "first");
    env.type_text(&view, " unsaved");
    assert!(env.notes.read_with(&env.cx, |notes, _| notes.pending(&id)));

    // The deletion is running and has not finished, as it may fail and keep the note.
    let started = env
        .notes
        .update(&mut env.cx, |notes, _| notes.mark_deleted_only(&id));
    assert!(started);
    env.type_text(&view, " and more");
    assert_eq!(env.file(&id).as_deref(), Some("first"));
    env.cx.cx.update(|cx| cx.shutdown());

    assert_eq!(env.file(&id).as_deref(), Some("first unsaved and more"));
    assert!(env.entry(&id).is_some());
}
