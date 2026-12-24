//! Tests of `scratch: rename`, `ScratchNotes::create_with_text` and
//! `ScratchNotes::delete_if_unchanged`.

use bongos_minibuffer::SessionView;
use gpui::{BorrowAppContext as _, Entity, TestAppContext};
use settings::SettingsStore;
use zed_actions::minibuffer;

use crate::note_view_tests::{DELAY, Env, setup};
use crate::{NoteId, NoteView, RENAME_HOST, ScratchListView, ScratchNotesEvent, scratch};

/// The note tab setup, with the rename prompt routed to the minibuffer strip.
async fn setup_rename(cx: &mut TestAppContext) -> Env {
    let mut env = setup(cx).await;
    env.cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                let mut hosts = minibuffer.enabled_for.clone().unwrap_or_default();
                hosts.extend([RENAME_HOST.to_string(), "messages".to_string()]);
                minibuffer.enabled_for = Some(hosts);
            });
        });
    });
    env.cx.run_until_parked();
    env
}

/// The open prompt's text, if one is open.
fn prompt(env: &mut Env) -> Option<String> {
    env.cx.read(|cx| {
        let view = env.workspace.read(cx).active_modal::<SessionView>(cx)?;
        Some(view.read(cx).prompt_text().to_string())
    })
}

/// Runs `scratch: rename`, types `name` over the current name and confirms it.
fn rename_to(env: &mut Env, name: &str) {
    env.cx.dispatch_action(scratch::Rename);
    env.cx.run_until_parked();
    assert!(prompt(env).is_some(), "the rename prompt is open");
    env.cx.simulate_input(name);
    env.cx.dispatch_action(minibuffer::Confirm);
    env.cx.run_until_parked();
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

fn name_in_index(env: &Env, id: &NoteId) -> Option<String> {
    env.entry(id).and_then(|entry| entry.name)
}

fn list_names(env: &mut Env) -> Vec<String> {
    env.cx.dispatch_action(scratch::List);
    env.cx.run_until_parked();
    let list: Entity<ScratchListView> = env
        .cx
        .read(|cx| {
            env.workspace
                .read(cx)
                .active_item(cx)?
                .downcast::<ScratchListView>()
        })
        .expect("the active item is the list");
    env.cx.read(|cx| {
        list.read(cx)
            .model()
            .expect("the list is loaded")
            .rows
            .iter()
            .map(|row| row.preview.clone())
            .collect()
    })
}

#[gpui::test]
async fn rename_updates_the_list_and_the_tab(cx: &mut TestAppContext) {
    let mut env = setup_rename(cx).await;
    let (view, id) = written_note(&mut env, "milk");
    rename_to(&mut env, "groceries");

    assert_eq!(prompt(&mut env), None, "the prompt closed");
    assert_eq!(env.tab_text(&view), "groceries");
    assert_eq!(name_in_index(&env, &id).as_deref(), Some("groceries"));
    let note_name = env
        .notes
        .read_with(&env.cx, |notes, _| notes.note_name(&id));
    assert_eq!(note_name.as_deref(), Some("groceries"));
    assert_eq!(list_names(&mut env), vec!["groceries"]);
}

#[gpui::test]
async fn an_invalid_name_is_refused_and_the_prompt_stays_open(cx: &mut TestAppContext) {
    let mut env = setup_rename(cx).await;
    let (view, id) = written_note(&mut env, "milk");
    rename_to(&mut env, "a/b");

    assert!(prompt(&mut env).is_some(), "the prompt stays open");
    assert_eq!(env.tab_text(&view), "scratch-1");
    assert_eq!(name_in_index(&env, &id).as_deref(), Some("scratch-1"));

    // The user edits the input and tries again.
    env.cx.dispatch_action(editor::actions::SelectAll);
    env.cx.simulate_input("ab");
    env.cx.dispatch_action(minibuffer::Confirm);
    env.cx.run_until_parked();
    assert_eq!(prompt(&mut env), None);
    assert_eq!(env.tab_text(&view), "ab");
}

#[gpui::test]
async fn a_taken_name_is_refused_ignoring_case(cx: &mut TestAppContext) {
    let mut env = setup_rename(cx).await;
    let (_first, first_id) = written_note(&mut env, "milk");
    let (second, second_id) = written_note(&mut env, "eggs");
    // The second note's own name is scratch-2; the first holds scratch-1.
    rename_to(&mut env, "SCRATCH-1");

    assert!(prompt(&mut env).is_some(), "the prompt stays open");
    assert_eq!(env.tab_text(&second), "scratch-2");
    assert_eq!(
        name_in_index(&env, &second_id).as_deref(),
        Some("scratch-2")
    );
    assert_eq!(name_in_index(&env, &first_id).as_deref(), Some("scratch-1"));
}

#[gpui::test]
async fn renaming_while_typing_keeps_the_text(cx: &mut TestAppContext) {
    let mut env = setup_rename(cx).await;
    let view = env.new_note();
    let id = env.id(&view);
    env.type_text(&view, "milk");
    assert_eq!(env.file(&id), None, "the first write is still pending");

    rename_to(&mut env, "groceries");
    assert_eq!(env.tab_text(&view), "groceries");
    assert!(
        env.notes.read_with(&env.cx, |notes, _| notes.pending(&id)),
        "the pending autosave is kept"
    );
    assert_eq!(env.text(&view), "milk");

    env.type_text(&view, " eggs");
    env.advance(DELAY);
    assert_eq!(env.text(&view), "milk eggs");
    assert_eq!(env.file(&id).as_deref(), Some("milk eggs"));
    assert_eq!(name_in_index(&env, &id).as_deref(), Some("groceries"));
    assert_eq!(env.tab_text(&view), "groceries");
}

#[gpui::test]
async fn create_with_text_writes_once_and_lists_the_note(cx: &mut TestAppContext) {
    let mut env = setup_rename(cx).await;
    env.events.borrow_mut().clear();
    let creating = env.notes.update(&mut env.cx, |notes, cx| {
        notes.create_with_text("Recipe".to_string(), "flour".to_string(), cx)
    });
    env.cx.run_until_parked();
    let id = creating.await.expect("the note is created");

    assert_eq!(env.file(&id).as_deref(), Some("flour"));
    assert_eq!(name_in_index(&env, &id).as_deref(), Some("Recipe"));
    let changed = env
        .events
        .borrow()
        .iter()
        .filter(|event| **event == ScratchNotesEvent::NotesChanged)
        .count();
    assert_eq!(changed, 1, "one write, one change");
    assert_eq!(list_names(&mut env), vec!["Recipe"]);

    let taken = env.notes.update(&mut env.cx, |notes, cx| {
        notes.create_with_text("recipe".to_string(), "other".to_string(), cx)
    });
    env.cx.run_until_parked();
    assert!(taken.await.is_err(), "a taken name is refused");
    let invalid = env.notes.update(&mut env.cx, |notes, cx| {
        notes.create_with_text(".hidden".to_string(), "other".to_string(), cx)
    });
    env.cx.run_until_parked();
    assert!(invalid.await.is_err(), "an invalid name is refused");
    assert_eq!(env.file(&id).as_deref(), Some("flour"));
}

#[gpui::test]
async fn delete_if_unchanged_keeps_a_changed_note(cx: &mut TestAppContext) {
    let mut env = setup_rename(cx).await;
    let (view, id) = written_note(&mut env, "milk");
    let reading = env
        .notes
        .update(&mut env.cx, |notes, cx| notes.note_fingerprint(&id, cx));
    env.cx.run_until_parked();
    let print = reading.await.expect("the note has a fingerprint");

    env.type_text(&view, " eggs");
    env.advance(DELAY);
    assert_eq!(env.file(&id).as_deref(), Some("milk eggs"));

    let deleting = env.notes.update(&mut env.cx, |notes, cx| {
        notes.delete_if_unchanged(id.clone(), print, cx)
    });
    env.cx.run_until_parked();
    assert!(!deleting.await, "a changed note is not deleted");
    assert_eq!(env.file(&id).as_deref(), Some("milk eggs"));
    assert!(env.entry(&id).is_some());
}

#[gpui::test]
async fn delete_if_unchanged_removes_an_unchanged_note(cx: &mut TestAppContext) {
    let mut env = setup_rename(cx).await;
    let (_view, id) = written_note(&mut env, "milk");
    let reading = env
        .notes
        .update(&mut env.cx, |notes, cx| notes.note_fingerprint(&id, cx));
    env.cx.run_until_parked();
    let print = reading.await.expect("the note has a fingerprint");

    let deleting = env.notes.update(&mut env.cx, |notes, cx| {
        notes.delete_if_unchanged(id.clone(), print, cx)
    });
    env.cx.run_until_parked();
    assert!(deleting.await, "an unchanged note is deleted");
    env.cx.run_until_parked();
    assert_eq!(env.file(&id), None);
    assert_eq!(env.entry(&id), None);
}
