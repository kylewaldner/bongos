//! Tests of `notes: copy to other project` and `notes: move to other project` with a scratch note
//! as the source: an empty note, a failed write, check or deletion, what the list keeps after a
//! copy and a move, the tab that follows a move, an edit landing after the copy, and the copy's
//! modified time. Each test has its own temporary folders and the scratch store's pinned clock,
//! and waits on conditions, never on time.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use bongos_save_flow_model::Purpose;
use bongos_scratch::{NoteId, NoteView, ScratchListView};
use bongos_work::model::layout;
use chrono::{TimeZone as _, Utc};
use editor::Editor;
use gpui::{AppContext as _, Entity, TestAppContext};

use super::{Env, Options, file_names, setup};
use crate::{
    EMPTY_NOTE_MESSAGE, copied_message, kept_after_edit_message, moved_message,
    not_deleted_message, notes,
};

const OTHER_TITLE: &str = "Payroll";
const NOTE_TEXT: &str = "milk\neggs\n";

fn two_projects() -> Options {
    Options {
        project: true,
        second_project: true,
        save_flow: true,
        ..Options::default()
    }
}

/// A copy whose read-back differs from what was written.
fn corrupt_readback(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = fs::read(path)?;
    bytes.push(b'!');
    Ok(bytes)
}

impl Env {
    fn payroll_notes(&self) -> PathBuf {
        layout::project_dir(&self.work_root, "payroll").join(layout::NOTES_DIR)
    }

    /// Writes the scratch note `name` holding `text`.
    async fn scratch_note(&mut self, name: &str, text: &str) -> NoteId {
        let (name, text) = (name.to_string(), text.to_string());
        let creating = self.notes.update(&mut self.cx, |notes, cx| {
            notes.create_with_text(name, text, cx)
        });
        let id = creating.await.expect("the scratch note is written");
        self.cx.run_until_parked();
        id
    }

    /// Opens note `id` in the active pane, focused.
    async fn open_scratch_note(&mut self, id: &NoteId) -> Entity<NoteView> {
        let id = id.clone();
        let opening = self
            .workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                let pane = workspace.active_pane().clone();
                bongos_scratch::open_note(workspace, pane, id, window, cx)
            });
        let view = opening.await.expect("the scratch note opens");
        self.cx.run_until_parked();
        view
    }

    /// Opens a new note, never written, in the active pane.
    async fn open_new_scratch_note(&mut self) -> Entity<NoteView> {
        let id = self
            .notes
            .update(&mut self.cx, |notes, cx| notes.new_note(cx));
        self.open_scratch_note(&id).await
    }

    fn note_editor(&mut self, view: &Entity<NoteView>) -> Entity<Editor> {
        self.cx.read(|cx| view.read(cx).editor().clone())
    }

    fn activate_note(&mut self, view: &Entity<NoteView>) {
        let view = view.clone();
        self.workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                workspace.activate_item(&view, true, true, window, cx);
            });
        self.cx.run_until_parked();
    }

    /// Adds `scratch: list` to the active pane and waits until it shows a row.
    async fn open_list(&mut self) {
        let notes = self.notes.clone();
        self.workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                let view = cx.new(|cx| ScratchListView::new(notes, cx));
                let pane = workspace.active_pane().clone();
                workspace.add_item(pane, Box::new(view), None, true, true, window, cx);
            });
        self.wait_until("the list to show its rows", |env| {
            env.cx.read(|cx| {
                env.workspace
                    .read(cx)
                    .active_item(cx)
                    .and_then(|item| item.downcast::<ScratchListView>())
                    .is_some_and(|list| list.read(cx).current_id().is_some())
            })
        })
        .await;
    }

    /// The names of the notes `scratch: list` lists.
    async fn listed(&mut self) -> Vec<String> {
        let reading = self.notes.update(&mut self.cx, |notes, cx| notes.notes(cx));
        let mut names: Vec<String> = reading
            .await
            .map(|list| list.notes.into_iter().map(|note| note.name).collect())
            .unwrap_or_default();
        names.sort();
        names
    }

    /// Runs the command, picks the project matching `query`, and answers `name` (nothing for the
    /// default) in the name session.
    fn send_to(&mut self, purpose: Purpose, query: &str, name: &str) {
        match purpose {
            Purpose::Move => self.cx.dispatch_action(notes::MoveToOtherProject),
            _ => self.cx.dispatch_action(notes::CopyToOtherProject),
        }
        self.cx.run_until_parked();
        self.pick(query);
        self.answer(name);
    }
}

#[gpui::test]
async fn an_empty_never_written_note_is_refused_and_stays_writable(cx: &mut TestAppContext) {
    let mut env = setup(cx, two_projects()).await;
    let view = env.open_new_scratch_note().await;
    let editor = env.note_editor(&view);

    for purpose in [Purpose::Copy, Purpose::Move] {
        match purpose {
            Purpose::Move => env.cx.dispatch_action(notes::MoveToOtherProject),
            _ => env.cx.dispatch_action(notes::CopyToOtherProject),
        }
        env.cx.run_until_parked();
        assert_eq!(env.prompt(), None, "no session opens for an empty note");
        assert_eq!(
            env.messages().last().map(String::as_str),
            Some(EMPTY_NOTE_MESSAGE)
        );
    }

    assert_eq!(file_names(&env.payroll_notes()), Vec::<String>::new());
    assert_eq!(
        env.scratch_note_texts(),
        Vec::<String>::new(),
        "nothing written"
    );
    assert!(!env.read_only(&editor));
    env.type_text(&editor, "x");
    assert_eq!(env.text(&editor), "x", "typing works");
}

#[gpui::test]
async fn a_failed_write_or_check_keeps_the_scratch_note_and_leaves_no_project_note(
    cx: &mut TestAppContext,
) {
    let mut env = setup(cx, two_projects()).await;
    let id = env.scratch_note("milk", NOTE_TEXT).await;
    let view = env.open_scratch_note(&id).await;
    let editor = env.note_editor(&view);

    env.update_hooks(|hooks| {
        hooks.note_ops.create = Arc::new(|_, _, _, _| Err(io::Error::other("disk full")))
    });
    env.send_to(Purpose::Move, "payroll", "");
    env.wait_until("the failed write", |env| {
        env.messages().contains(&"Not moved: disk full".to_string())
    })
    .await;
    assert_eq!(file_names(&env.payroll_notes()), Vec::<String>::new());
    assert_eq!(env.listed().await, ["milk"]);
    assert_eq!(env.scratch_note_texts(), [NOTE_TEXT]);
    assert_eq!(env.active_note(), Some(view.clone()), "its tab stays");
    assert!(!env.read_only(&editor), "writable again");

    env.update_hooks(|hooks| hooks.note_ops.readback = Arc::new(corrupt_readback));
    env.send_to(Purpose::Move, "payroll", "");
    env.wait_until("the failed check", |env| {
        env.messages()
            .iter()
            .any(|line| line.starts_with("Not moved: ") && line.contains("differs from its source"))
    })
    .await;
    assert_eq!(
        file_names(&env.payroll_notes()),
        Vec::<String>::new(),
        "the copy that differs is removed"
    );
    assert_eq!(env.listed().await, ["milk"]);
    assert_eq!(env.scratch_note_texts(), [NOTE_TEXT]);
    assert_eq!(env.active_note(), Some(view));
    assert!(!env.read_only(&editor));
    env.type_text(&editor, "x");
    assert_eq!(
        env.text(&editor),
        format!("x{NOTE_TEXT}"),
        "typing works again"
    );
}

#[gpui::test]
async fn a_failed_delete_keeps_both_notes_and_the_note_can_be_edited_again(
    cx: &mut TestAppContext,
) {
    let mut env = setup(cx, two_projects()).await;
    env.scratch_tab("*left*", "");
    let id = env.scratch_note("milk", NOTE_TEXT).await;
    let view = env.open_scratch_note(&id).await;
    let shown = env.note_editor(&view);
    env.set_cursor(&shown, 3);
    env.notes
        .read_with(&env.cx, |notes, _| notes.fail_deletes(Some("disk is full")));

    env.send_to(Purpose::Move, "payroll", "");
    let said = not_deleted_message("milk", OTHER_TITLE, "milk");
    env.wait_until("the failed delete", |env| {
        env.messages().contains(&said) && env.active_note().is_some()
    })
    .await;

    let copy = env.payroll_notes().join("milk.md");
    assert_eq!(fs::read_to_string(&copy).unwrap(), NOTE_TEXT);
    assert_eq!(env.listed().await, ["milk"]);
    assert_eq!(env.scratch_note_texts(), [NOTE_TEXT]);
    assert_eq!(
        env.tabs(),
        ["*left*", "milk"],
        "the note's tab is back in place"
    );
    let reopened = env.active_note().unwrap();
    let editor = env.note_editor(&reopened);
    assert_eq!(env.cursor(&editor), 3);
    assert!(!env.read_only(&editor));

    // Its deletion mark is cleared: what is typed into it is saved again.
    env.type_text(&editor, "x");
    let saved = "milxk\neggs\n".to_string();
    env.wait_until("the edit to be saved", |env| {
        env.scratch_note_texts() == [saved.clone()]
    })
    .await;
}

#[gpui::test]
async fn a_copy_from_the_list_keeps_the_note_listed_and_a_move_removes_it(cx: &mut TestAppContext) {
    let mut env = setup(cx, two_projects()).await;
    env.scratch_note("milk", NOTE_TEXT).await;
    env.open_list().await;

    env.send_to(Purpose::Copy, "payroll", "");
    let copied = copied_message("milk", OTHER_TITLE, "milk");
    env.wait_until("the copy", |env| env.messages().contains(&copied))
        .await;
    assert_eq!(
        env.listed().await,
        ["milk"],
        "a copy keeps the scratch note"
    );
    assert_eq!(env.scratch_note_texts(), [NOTE_TEXT]);
    assert_eq!(
        fs::read_to_string(env.payroll_notes().join("milk.md")).unwrap(),
        NOTE_TEXT
    );

    env.send_to(Purpose::Move, "payroll", "moved");
    let moved = moved_message("milk", OTHER_TITLE, "moved");
    env.wait_until("the move", |env| env.messages().contains(&moved))
        .await;
    assert_eq!(
        env.listed().await,
        Vec::<String>::new(),
        "a move removes it"
    );
    assert_eq!(env.scratch_note_texts(), Vec::<String>::new());
    assert_eq!(file_names(&env.payroll_notes()), ["milk.md", "moved.md"]);
    assert_eq!(
        fs::read_to_string(env.payroll_notes().join("moved.md")).unwrap(),
        NOTE_TEXT
    );
}

#[gpui::test]
async fn after_a_move_the_tab_shows_the_project_note_with_its_cursor(cx: &mut TestAppContext) {
    let mut env = setup(cx, two_projects()).await;
    env.scratch_tab("*left*", "");
    let id = env.scratch_note("milk", NOTE_TEXT).await;
    let view = env.open_scratch_note(&id).await;
    env.scratch_tab("*right*", "");
    env.activate_note(&view);
    let editor = env.note_editor(&view);
    env.set_cursor(&editor, 7);
    assert_eq!(env.tabs(), ["*left*", "milk", "*right*"]);

    env.send_to(Purpose::Move, "payroll", "");
    let moved = moved_message("milk", OTHER_TITLE, "milk");
    env.wait_until("the move and its tab", |env| {
        env.messages().contains(&moved) && env.active_note().is_none()
    })
    .await;

    let path = env.payroll_notes().join("milk.md");
    assert_eq!(fs::read_to_string(&path).unwrap(), NOTE_TEXT);
    let tabs = env.tabs();
    assert_eq!(tabs.len(), 3, "the scratch tab closed: {tabs:?}");
    assert_eq!(tabs[0], "*left*");
    assert!(
        tabs[1].ends_with("milk.md"),
        "the note kept its tab: {tabs:?}"
    );
    assert_eq!(tabs[2], "*right*");
    let shown = env.active_editor().expect("the project note is shown");
    assert_eq!(env.text(&shown), NOTE_TEXT);
    assert_eq!(env.cursor(&shown), 7);
    assert!(!env.read_only(&shown));
    let buffer = env.buffer(&shown);
    let shown_path = env.cx.read(|cx| {
        let file = buffer.read(cx).file().expect("a file buffer").clone();
        file.as_local().map(|file| file.abs_path(cx))
    });
    assert_eq!(shown_path, Some(path));
    assert_eq!(env.listed().await, Vec::<String>::new());
}

#[gpui::test]
async fn an_edit_landing_after_the_copy_keeps_both_notes(cx: &mut TestAppContext) {
    let mut env = setup(cx, two_projects()).await;
    let id = env.scratch_note("milk", NOTE_TEXT).await;
    let view = env.open_scratch_note(&id).await;
    let editor = env.note_editor(&view);
    let release = env.hold_next_write();

    env.send_to(Purpose::Move, "payroll", "");
    let copy = env.payroll_notes().join("milk.md");
    env.wait_until("the copy", |env| {
        env.payroll_notes().join("milk.md").exists()
    })
    .await;
    // An edit reaches the note after its text was copied.
    let buffer = env.buffer(&editor);
    buffer.update(&mut env.cx, |buffer, cx| {
        buffer.edit([(0..0, "late ")], None, cx)
    });
    release.send(()).unwrap();
    let kept = kept_after_edit_message("milk", OTHER_TITLE, "milk");
    env.wait_until("the kept note", |env| env.messages().contains(&kept))
        .await;

    assert_eq!(fs::read_to_string(&copy).unwrap(), NOTE_TEXT);
    assert_eq!(env.listed().await, ["milk"]);
    assert_eq!(env.active_note(), Some(view));
    assert!(!env.read_only(&editor));
    let edited = format!("late {NOTE_TEXT}");
    env.wait_until("the edit to be saved", |env| {
        env.scratch_note_texts() == [edited.clone()]
    })
    .await;
}

#[gpui::test]
async fn the_copy_has_the_scratch_notes_modified_date_as_its_mtime(cx: &mut TestAppContext) {
    let mut env = setup(cx, two_projects()).await;
    let id = env.scratch_note("milk", NOTE_TEXT).await;
    env.open_scratch_note(&id).await;

    env.send_to(Purpose::Copy, "payroll", "kept");
    let copied = copied_message("milk", OTHER_TITLE, "kept");
    env.wait_until("the copy", |env| env.messages().contains(&copied))
        .await;

    let copy = env.payroll_notes().join("kept.md");
    assert_eq!(fs::read_to_string(&copy).unwrap(), NOTE_TEXT);
    // The scratch store's pinned clock wrote the note's modified date.
    let modified = SystemTime::from(Utc.with_ymd_and_hms(2026, 3, 4, 9, 0, 0).unwrap());
    assert_eq!(fs::metadata(&copy).unwrap().modified().unwrap(), modified);
    assert_eq!(env.listed().await, ["milk"]);
}
