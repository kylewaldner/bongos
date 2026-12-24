//! Tests of the names notes show: `scratch: new` holds `scratch-<n>` in memory, the tab and the
//! list show the name, and typing never changes it.

use std::sync::Arc;

use bongos_scratch_model::NoteStore;

use crate::note_view_tests::{DELAY, Env, TestClock, at, setup, setup_with};
use crate::{NoteId, ScratchClock, ScratchListView, scratch};
use gpui::{Entity, TestAppContext};
use parking_lot::Mutex;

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
async fn a_new_note_tab_shows_scratch_1(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let view = env.new_note();
    assert_eq!(env.tab_text(&view), "scratch-1");
    let id = env.id(&view);
    assert_eq!(env.entry(&id), None, "the name is held in memory only");
}

#[gpui::test]
async fn a_second_new_note_gets_scratch_2(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let first = env.new_note();
    let first_id = env.id(&first);
    env.type_text(&first, "milk");
    env.advance(DELAY);
    assert_eq!(name_in_index(&env, &first_id).as_deref(), Some("scratch-1"));

    let second = env.new_note();
    assert_eq!(env.tab_text(&second), "scratch-2");
    assert_eq!(env.tab_text(&first), "scratch-1");
}

#[gpui::test]
async fn editing_the_first_line_keeps_the_name(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let view = env.new_note();
    let id = env.id(&view);
    env.type_text(&view, "# Shopping list\nmilk");
    assert_eq!(env.tab_text(&view), "scratch-1");
    env.advance(DELAY);
    assert_eq!(env.tab_text(&view), "scratch-1");
    assert_eq!(name_in_index(&env, &id).as_deref(), Some("scratch-1"));

    env.clear(&view);
    env.type_text(&view, "# Other\nmilk");
    env.advance(DELAY);
    assert_eq!(env.tab_text(&view), "scratch-1");
    assert_eq!(name_in_index(&env, &id).as_deref(), Some("scratch-1"));
}

#[gpui::test]
async fn the_list_shows_names(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let first = env.new_note();
    *env.clock.0.lock() = at(10);
    env.type_text(&first, "milk");
    env.advance(DELAY);
    let second = env.new_note();
    *env.clock.0.lock() = at(11);
    env.type_text(&second, "eggs");
    env.advance(DELAY);

    assert_eq!(list_names(&mut env), vec!["scratch-2", "scratch-1"]);
}

#[gpui::test]
async fn an_unwritten_reserved_name_is_taken_by_the_next_new_note(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let first = env.new_note();
    assert_eq!(env.tab_text(&first), "scratch-1");
    let second = env.new_note();
    assert_eq!(env.tab_text(&second), "scratch-2");
    let second_id = env.id(&second);

    env.type_text(&second, "eggs");
    env.advance(DELAY);
    assert_eq!(
        name_in_index(&env, &second_id).as_deref(),
        Some("scratch-2")
    );
    assert_eq!(env.tab_text(&first), "scratch-1", "still held");
    let third = env.new_note();
    assert_eq!(env.tab_text(&third), "scratch-3");
}

#[gpui::test]
async fn a_refresh_before_the_first_autosave_leaves_one_scratch_1(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let view = env.new_note();
    let id = env.id(&view);
    // A file with no entry, which the refresh names.
    let orphan = NoteId::parse("20260304-080000-oooo").expect("an id");
    std::fs::write(env.dirs.note_path(&orphan), "orphan").expect("the file is written");

    let refreshing = env.notes.update(&mut env.cx, |notes, cx| notes.refresh(cx));
    env.cx.run_until_parked();
    refreshing.await.expect("the refresh succeeds");
    assert_eq!(name_in_index(&env, &orphan).as_deref(), Some("scratch-2"));
    assert_eq!(env.entry(&id), None);

    env.type_text(&view, "milk");
    env.advance(DELAY);
    assert_eq!(name_in_index(&env, &id).as_deref(), Some("scratch-1"));
    assert_eq!(env.tab_text(&view), "scratch-1");
    let bytes = std::fs::read(env.dirs.index_path()).expect("the index is saved");
    let index = bongos_scratch_model::Index::parse(&bytes).expect("the index parses");
    let mut names: Vec<_> = index
        .notes
        .values()
        .filter_map(|entry| entry.name.clone())
        .collect();
    names.sort();
    assert_eq!(names, vec!["scratch-1", "scratch-2"], "no duplicate");
}

#[gpui::test]
async fn a_new_note_before_the_store_opens_gets_a_free_name(cx: &mut TestAppContext) {
    let mut env = setup_with(cx, false).await;
    let clock: Arc<dyn ScratchClock> = Arc::new(TestClock(Mutex::new(at(8))));
    let existing = NoteId::parse("20260304-080000-eeee").expect("an id");
    {
        let (mut store, _) =
            NoteStore::open(env.dirs.clone(), clock, &[]).expect("the folder opens");
        store
            .create_named(&existing, "scratch-1", "old", at(8))
            .expect("the note is created");
    }

    let id = env
        .notes
        .update(&mut env.cx, |notes, cx| notes.new_note(cx));
    let before = env
        .notes
        .read_with(&env.cx, |notes, _| notes.note_name(&id));
    assert_eq!(before, None, "the store has not opened yet");
    env.cx.run_until_parked();
    let after = env
        .notes
        .read_with(&env.cx, |notes, _| notes.note_name(&id));
    assert_eq!(after.as_deref(), Some("scratch-2"));
}
