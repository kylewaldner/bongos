//! Tests of a note written by two processes at once. Each process has its own note store over one
//! temp folder: the app's registry is one, and a bare [`NoteStore`] opened by the test stands for
//! the other. A refused write is kept as a separate note, a clean note reloads when it gains
//! focus, and two windows of one process share the note and write it once.

use std::sync::Arc;

use bongos_scratch_model::{NoteStore, WriteOutcome};
use chrono::{DateTime, Duration as Days, Utc};
use gpui::{Entity, Focusable as _, VisualTestContext, WindowHandle};
use parking_lot::Mutex;
use project::Project;
use workspace::MultiWorkspace;

use crate::note_view_tests::{DELAY, Env, TestClock, at, setup};
use crate::{
    CONFLICT_COPY_MESSAGE, NoteId, NoteView, RELOADED_MESSAGE, ScratchClock, ScratchNotesEvent,
    open_note,
};

/// The fixture's first date, which `setup`'s clock starts at, moved by `hours`.
fn later(hours: i64) -> DateTime<Utc> {
    at(9) + Days::hours(hours)
}

/// The other process's store over the same folder, with its own clock at `now`.
fn other_process(env: &Env, now: DateTime<Utc>) -> NoteStore {
    let clock: Arc<dyn ScratchClock> = Arc::new(TestClock(Mutex::new(now)));
    let (store, _) = NoteStore::open(env.dirs.clone(), clock, &[]).expect("the other store opens");
    store
}

/// The other process reads note `id` and writes `text` over it at `now`.
fn write_from_other_process(env: &Env, id: &NoteId, text: &str, now: DateTime<Utc>) {
    let mut store = other_process(env, now);
    let (_, print) = store.read_note(id).expect("the note has a file");
    let outcome = store
        .write_note(id, text, now, Some(&print), None)
        .expect("the other process writes");
    assert!(matches!(outcome, WriteOutcome::Written(_)), "{outcome:?}");
}

/// Every note in the folder with its text, as a later process opening the folder sees it.
fn notes_on_disk(env: &Env) -> Vec<(NoteId, String)> {
    let store = other_process(env, later(10));
    let mut notes: Vec<(NoteId, String)> = store
        .notes()
        .into_iter()
        .map(|meta| {
            let (text, _) = store.read_note(&meta.id).expect("the note reads");
            (meta.id, text)
        })
        .collect();
    notes.sort_by(|a, b| a.1.cmp(&b.1));
    notes
}

/// A new note in `env`'s window with `text`, written.
fn written_note(env: &mut Env, text: &str) -> (Entity<NoteView>, NoteId) {
    let view = env.new_note();
    let id = env.id(&view);
    env.type_text(&view, text);
    env.advance(DELAY);
    assert_eq!(env.file(&id).as_deref(), Some(text));
    (view, id)
}

/// Opens note `id` in `env`'s active pane, activating its tab there.
async fn focus_note(env: &mut Env, id: &NoteId) -> Entity<NoteView> {
    let pane = env.active_pane();
    let opening = env
        .workspace
        .update_in(&mut env.cx, |workspace, window, cx| {
            open_note(workspace, pane, id.clone(), window, cx)
        });
    env.cx.run_until_parked();
    opening.await.expect("the note opens")
}

#[gpui::test]
async fn a_refused_write_keeps_both_texts_as_two_notes(cx: &mut gpui::TestAppContext) {
    let mut env = setup(cx).await;
    let (view, id) = written_note(&mut env, "shopping\nmilk");
    write_from_other_process(&env, &id, "shopping\neggs", later(1));

    *env.clock.0.lock() = later(2);
    env.type_text(&view, " and bread");
    env.advance(DELAY);

    let copy = env.id(&view);
    assert_ne!(copy, id, "the tab moved to the copy");
    assert_eq!(env.file(&id).as_deref(), Some("shopping\neggs"));
    assert_eq!(env.file(&copy).as_deref(), Some("shopping\nmilk and bread"));
    let entry = env.entry(&copy).expect("the copy has its own entry");
    assert_eq!(entry.created, later(2), "the copy is created now");
    assert_eq!(entry.opened, Some(later(2)), "the copy is open");
    assert!(
        env.echoed()
            .iter()
            .any(|line| line == CONFLICT_COPY_MESSAGE),
        "{:?}",
        env.echoed()
    );
    assert!(env.events.borrow().contains(&ScratchNotesEvent::Moved {
        from: id.clone(),
        to: copy.clone(),
    }));
    assert_eq!(
        notes_on_disk(&env),
        vec![
            (id.clone(), "shopping\neggs".to_string()),
            (copy.clone(), "shopping\nmilk and bread".to_string()),
        ]
    );

    // The moved note goes on writing under its new id; the other text is left alone.
    env.type_text(&view, " and jam");
    env.advance(DELAY);
    assert_eq!(
        env.file(&copy).as_deref(),
        Some("shopping\nmilk and bread and jam")
    );
    assert_eq!(env.file(&id).as_deref(), Some("shopping\neggs"));
}

#[gpui::test]
async fn a_conflict_copy_gets_the_next_free_name(cx: &mut gpui::TestAppContext) {
    let mut env = setup(cx).await;
    let (view, id) = written_note(&mut env, "shopping\nmilk");
    assert_eq!(
        env.entry(&id).and_then(|entry| entry.name).as_deref(),
        Some("scratch-1")
    );
    let held = env.new_note();
    assert_eq!(env.tab_text(&held), "scratch-2", "held, not written");
    write_from_other_process(&env, &id, "shopping\neggs", later(1));

    env.type_text(&view, " and bread");
    env.advance(DELAY);

    let copy = env.id(&view);
    assert_ne!(copy, id);
    assert_eq!(env.tab_text(&view), "scratch-3");
    assert_eq!(
        env.entry(&copy).and_then(|entry| entry.name).as_deref(),
        Some("scratch-3")
    );
    assert_eq!(
        env.entry(&id).and_then(|entry| entry.name).as_deref(),
        Some("scratch-1")
    );
}

#[gpui::test]
async fn the_conflict_copy_keeps_its_tab_title_and_focus(cx: &mut gpui::TestAppContext) {
    let mut env = setup(cx).await;
    let (view, id) = written_note(&mut env, "plans\nmonday");
    let buffer = env.buffer(&view);
    let pane = env.active_pane();
    let tabs_before = env.cx.read(|cx| pane.read(cx).items_len());
    write_from_other_process(&env, &id, "other plans", later(1));

    env.type_text(&view, " and tuesday");
    env.advance(DELAY);

    assert_ne!(env.id(&view), id, "the tab moved to the copy");
    assert_eq!(
        env.active_note(),
        Some(view.clone()),
        "the same tab is active"
    );
    assert_eq!(
        env.tab_text(&view),
        "scratch-2",
        "the copy has the next free name"
    );
    assert_eq!(env.buffer(&view), buffer, "the same buffer");
    let editor = env.editor(&view);
    assert!(
        env.cx
            .update(|window, cx| editor.focus_handle(cx).is_focused(window)),
        "the note's editor keeps the focus"
    );
    let tabs_after = env.cx.read(|cx| pane.read(cx).items_len());
    assert_eq!(tabs_after, tabs_before, "no tab opened or closed");
    let open = env.notes.read_with(&env.cx, |notes, _| notes.buffer(&id));
    assert_eq!(open, None, "the old id is not open: no second buffer");
}

#[gpui::test]
async fn a_clean_note_reloads_when_its_tab_gains_focus(cx: &mut gpui::TestAppContext) {
    let mut env = setup(cx).await;
    let (view, id) = written_note(&mut env, "draft one");
    env.new_note();
    write_from_other_process(&env, &id, "draft two\nfrom elsewhere", later(1));
    assert_eq!(env.text(&view), "draft one", "no file watcher");

    let focused = focus_note(&mut env, &id).await;
    assert_eq!(focused, view);
    assert_eq!(env.text(&view), "draft two\nfrom elsewhere");
    assert_eq!(env.id(&view), id, "a reload keeps the id");
    assert!(
        env.echoed().iter().any(|line| line == RELOADED_MESSAGE),
        "{:?}",
        env.echoed()
    );
}

#[gpui::test]
async fn a_reload_is_one_undo_step(cx: &mut gpui::TestAppContext) {
    let mut env = setup(cx).await;
    let (view, id) = written_note(&mut env, "first words");
    env.new_note();
    write_from_other_process(&env, &id, "second words", later(1));
    focus_note(&mut env, &id).await;
    assert_eq!(env.text(&view), "second words");

    let buffer = env.buffer(&view);
    buffer.update(&mut env.cx, |buffer, cx| buffer.undo(cx));
    env.cx.run_until_parked();
    assert_eq!(
        env.text(&view),
        "first words",
        "one undo takes the reload back"
    );
    buffer.update(&mut env.cx, |buffer, cx| buffer.redo(cx));
    env.cx.run_until_parked();
    assert_eq!(env.text(&view), "second words");
}

#[gpui::test]
async fn a_reload_writes_nothing_back_and_keeps_modified(cx: &mut gpui::TestAppContext) {
    let mut env = setup(cx).await;
    let (view, id) = written_note(&mut env, "before");
    env.new_note();
    write_from_other_process(&env, &id, "after", later(1));
    let path = env.dirs.note_path(&id);
    let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
    let entry = env.entry(&id).expect("the other process's entry");
    assert_eq!(entry.modified, later(1));

    *env.clock.0.lock() = later(3);
    focus_note(&mut env, &id).await;
    assert_eq!(env.text(&view), "after");
    env.events.borrow_mut().clear();
    env.advance(DELAY * 3);

    assert_eq!(env.file(&id).as_deref(), Some("after"));
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), mtime);
    assert_eq!(env.entry(&id).expect("the entry stays").modified, later(1));
    assert!(
        !env.events
            .borrow()
            .contains(&ScratchNotesEvent::NotesChanged),
        "nothing was written"
    );
    assert!(!env.notes.read_with(&env.cx, |notes, _| notes.pending(&id)));
}

#[gpui::test]
async fn two_windows_share_the_note_and_write_it_once(cx: &mut gpui::TestAppContext) {
    let mut env = setup(cx).await;
    let (view, id) = written_note(&mut env, "shared");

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
        open_note(workspace, pane, id.clone(), window, cx)
    });
    second_cx.run_until_parked();
    let other = opening.await.expect("the note opens in the second window");
    assert_ne!(other, view);
    let other_editor = second_cx.read(|cx| other.read(cx).editor().clone());
    let other_buffer = second_cx.read(|cx| {
        other_editor
            .read(cx)
            .buffer()
            .read(cx)
            .as_singleton()
            .expect("a note is one buffer")
    });
    assert_eq!(
        other_buffer,
        env.buffer(&view),
        "one buffer for both windows"
    );

    env.events.borrow_mut().clear();
    env.type_text(&view, " text");
    other_editor.update_in(&mut second_cx, |editor, window, cx| {
        editor.move_to_end(&editor::actions::MoveToEnd, window, cx);
        editor.handle_input(" more", window, cx)
    });
    second_cx.run_until_parked();
    assert_eq!(
        second_cx.read(|cx| other_buffer.read(cx).text()),
        "shared text more"
    );
    env.advance(DELAY);

    let writes = env
        .events
        .borrow()
        .iter()
        .filter(|event| **event == ScratchNotesEvent::NotesChanged)
        .count();
    assert_eq!(writes, 1, "one write for both windows");
    assert_eq!(env.file(&id).as_deref(), Some("shared text more"));
    assert_eq!(env.id(&view), id);
    assert_eq!(second_cx.read(|cx| other.read(cx).id().clone()), id);
    assert!(
        !env.events
            .borrow()
            .iter()
            .any(|event| matches!(event, ScratchNotesEvent::Moved { .. })),
        "one process never conflicts with itself"
    );
}

#[gpui::test]
async fn quitting_keeps_a_refused_note_as_a_copy(cx: &mut gpui::TestAppContext) {
    let mut env = setup(cx).await;
    let (view, id) = written_note(&mut env, "notes\nalpha");
    write_from_other_process(&env, &id, "notes\nbeta", later(1));
    env.type_text(&view, " gamma");

    env.cx.cx.update(|cx| cx.shutdown());

    let notes = notes_on_disk(&env);
    let texts: Vec<&str> = notes.iter().map(|(_, text)| text.as_str()).collect();
    assert_eq!(texts, vec!["notes\nalpha gamma", "notes\nbeta"]);
    assert_eq!(notes[1].0, id, "the other text stays in the note's file");
    assert_ne!(notes[0].0, id, "the quitting text is a separate note");
}
