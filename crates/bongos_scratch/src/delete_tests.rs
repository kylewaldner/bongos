//! Tests of `scratch: delete`: the question, what `no` and a cancel keep, what `yes` removes in
//! every window, and the writes that race it: a pending autosave, a write waiting on the store
//! mutex and a note moved to a new id by a refused write.

use std::sync::Arc;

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
use crate::{
    CONFLICT_COPY_MESSAGE, DELETE_HOST, NO_NOTE_MESSAGE, NOT_DELETED_PREFIX, NoteId, NoteView,
    ScratchClock, ScratchListView, ScratchNotesEvent, UNTITLED_NOTE, delete_prompt, note_tab,
    scratch, scratch_list,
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
    let (mut store, _) = NoteStore::open(env.dirs.clone(), clock).expect("the other store opens");
    let (_, print) = store.read_note(id).expect("the note has a file");
    let outcome = store
        .write_note(id, text, now, Some(&print))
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

#[gpui::test]
async fn a_write_waiting_on_the_store_when_yes_lands_writes_nothing(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let (view, id) = written_note(&mut env, "draft");
    env.type_text(&view, " second");
    drop(view);

    // The test holds the store mutex, so the write spawned now waits for it. Nothing here may
    // run the executor while the mutex is held: the waiting write would block the test thread.
    let store = env.notes.read_with(&env.cx, |notes, _| notes.store_mutex());
    let held = store.lock();
    env.notes
        .update(&mut env.cx, |notes, cx| notes.flush(&id, cx));
    // The yes lands, as the question's answer does it: the tab's id is resolved now. It takes
    // no store lock on the main thread and marks the note at once.
    env.notes.update(&mut env.cx, |notes, cx| {
        let id = notes.current_id(&id);
        notes.delete_note(id, cx).detach();
    });
    assert!(
        is_deleted(&mut env, &id),
        "yes marks the note before the write runs"
    );
    drop(held);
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
        .read_with(&env.cx, |notes, _| notes.fail_writes(Some("disk is full")));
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
        .read_with(&env.cx, |notes, _| notes.fail_writes(None));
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
        let (mut store, _) = NoteStore::open(dirs.clone(), clock.clone()).expect("it opens");
        store
            .write_note(&id, "gone", at(9), None)
            .expect("it writes");
    }
    // A crash between the file's removal and the entry's.
    std::fs::remove_file(dirs.note_path(&id)).expect("the file is removed");
    let (store, _) = NoteStore::open(dirs, clock).expect("it opens again");
    assert!(store.fingerprint(&id).is_none());
    assert!(store.notes().is_empty());
}
