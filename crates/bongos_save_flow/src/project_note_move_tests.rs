//! Tests of `notes: copy to other project` and `notes: move to other project`: the folder a
//! target without notes gets, what a failed copy, verify or move leaves, the save of an unsaved
//! source, a taken name, the tab that follows a move, and the commands' palette gating. Each test
//! has its own temporary folders, sets every modified time it checks itself, and waits on
//! conditions, never on time.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bongos_notes::Scope;
use bongos_notes_model::ops::{
    copy_note_as_with, create_named_note, move_note_as, move_note_as_checked_with,
};
use bongos_save_flow_model::Purpose;
use bongos_work::model::layout;
use command_palette_hooks::CommandPaletteFilter;
use db::kvp::KeyValueStore;
use editor::Editor;
use gpui::{Action as _, BorrowAppContext as _, Entity, TestAppContext};
use parking_lot::Mutex;
use settings::SettingsStore;
use workspace::OpenOptions;

use super::{Env, Options, PROJECT_SLUG, PROJECT_TITLE, file_names, setup};
use crate::project_note_move::{NoteOp, NoteOps, moved_with_warning_message, transfer};
use crate::{NAME_PROMPT, WHERE_PROMPT, copied_message, gated_action_types, moved_message, notes};

const OTHER_SLUG: &str = "payroll";
const OTHER_TITLE: &str = "Payroll";
const MAKE_PROJECT: &str = "Make a new project";
const SOURCE_TEXT: &str = "first line\nsecond line\n";

/// The modified time every source note is given, so no check reads the clock.
fn pinned_mtime() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000)
}

fn mtime_of(path: &Path) -> SystemTime {
    fs::metadata(path).unwrap().modified().unwrap()
}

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

fn crossing_rename(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::CrossesDevices))
}

/// A cross-device move whose read-back of the copy records, each time it runs, whether the
/// source and the copy both exist, then reads the copy (corrupted when `corrupt`).
fn recording_cross_disk_move(seen: Arc<Mutex<Vec<(bool, bool)>>>, corrupt: bool) -> NoteOp {
    Arc::new(move |src_dir, rel, dst_dir, name| {
        let source = src_dir.join(layout::NOTES_DIR).join(rel);
        let seen = seen.clone();
        let readback = move |copy: &Path| {
            seen.lock().push((source.exists(), copy.exists()));
            if corrupt {
                corrupt_readback(copy)
            } else {
                fs::read(copy)
            }
        };
        move_note_as_checked_with(src_dir, rel, dst_dir, name, &crossing_rename, &readback)
    })
}

impl Env {
    fn source_dir(&self) -> PathBuf {
        layout::project_dir(&self.work_root, PROJECT_SLUG)
    }

    fn other_dir(&self) -> PathBuf {
        layout::project_dir(&self.work_root, OTHER_SLUG)
    }

    fn other_notes(&self) -> PathBuf {
        self.other_dir().join(layout::NOTES_DIR)
    }

    /// Writes the project note `draft.md` of `Invoicing` holding [`SOURCE_TEXT`], with the pinned
    /// modified time, and opens it in the active pane.
    async fn open_source(&mut self) -> (PathBuf, Entity<Editor>) {
        let path = create_named_note(
            &self.source_dir(),
            "draft",
            SOURCE_TEXT,
            Some(pinned_mtime()),
        )
        .unwrap();
        let editor = self.open_file(&path).await;
        (path, editor)
    }

    async fn open_file(&mut self, path: &Path) -> Entity<Editor> {
        let path = path.to_path_buf();
        let opening = self
            .workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                workspace.open_abs_path(path, OpenOptions::default(), window, cx)
            });
        let item = opening.await.expect("the note opens");
        self.cx.run_until_parked();
        item.downcast::<Editor>().expect("an editor")
    }

    fn set_note_ops(&mut self, change: impl FnOnce(&mut NoteOps)) {
        self.update_hooks(|hooks| change(&mut hooks.note_ops));
    }

    /// Runs the command, picks the project matching `query`, and answers `name` (nothing for the
    /// default) in the name session.
    fn transfer_to(&mut self, purpose: Purpose, query: &str, name: &str) {
        match purpose {
            Purpose::Move => self.cx.dispatch_action(notes::MoveToOtherProject),
            _ => self.cx.dispatch_action(notes::CopyToOtherProject),
        }
        self.cx.run_until_parked();
        self.pick(query);
        self.answer(name);
    }

    fn assert_source_untouched(&mut self, path: &Path, editor: &Entity<Editor>) {
        assert_eq!(fs::read_to_string(path).unwrap(), SOURCE_TEXT);
        assert_eq!(mtime_of(path), pinned_mtime());
        assert_eq!(self.text(editor), SOURCE_TEXT);
        assert!(!self.read_only(editor), "the source is writable again");
        assert_eq!(self.active_editor(), Some(editor.clone()), "its tab stays");
        assert_eq!(self.prompt(), None);
    }

    fn set_save_flow_setting(&mut self, on: bool) {
        self.cx.update(|_, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.scratch_buffers.get_or_insert_default().save_flow = Some(on);
                });
            });
        });
        self.cx.run_until_parked();
    }

    fn hidden(&mut self, action: &dyn gpui::Action) -> bool {
        self.cx.read(|cx| {
            CommandPaletteFilter::try_global(cx)
                .expect("the palette filter is installed")
                .is_hidden(action)
        })
    }

    /// The notes scope of the project titled `title`.
    fn scope_of(&mut self, title: &str) -> Scope {
        self.store.read_with(&self.cx, |store, _| {
            let tree = store.snapshot().expect("the Work tree is read");
            bongos_notes::resolve(&tree, None, None)
                .projects
                .into_iter()
                .find(|scope| scope.title == title)
                .expect("the project has a scope")
        })
    }
}

#[gpui::test]
async fn a_copy_to_a_project_without_notes_makes_its_folder_and_keeps_the_mtime(
    cx: &mut TestAppContext,
) {
    let mut env = setup(cx, two_projects()).await;
    let (source, editor) = env.open_source().await;
    assert!(
        !env.other_notes().exists(),
        "the target has no notes folder"
    );

    env.transfer_to(Purpose::Copy, "payroll", "");
    let done = copied_message("draft", OTHER_TITLE, "draft");
    env.wait_until("the copy", |env| env.messages().contains(&done))
        .await;

    let copy = env.other_notes().join("draft.md");
    assert_eq!(fs::read_to_string(&copy).unwrap(), SOURCE_TEXT);
    assert_eq!(mtime_of(&copy), pinned_mtime(), "the copy keeps the mtime");
    env.assert_source_untouched(&source, &editor);
}

#[gpui::test]
async fn a_failed_copy_leaves_the_source_and_its_tab_writable_with_a_message(
    cx: &mut TestAppContext,
) {
    let mut env = setup(cx, two_projects()).await;
    let (source, editor) = env.open_source().await;
    env.set_note_ops(|ops| ops.copy = Arc::new(|_, _, _, _| Err(io::Error::other("disk full"))));

    env.transfer_to(Purpose::Copy, "payroll", "kept");
    env.wait_until("the failure", |env| {
        env.messages()
            .contains(&"Not copied: disk full".to_string())
    })
    .await;

    env.assert_source_untouched(&source, &editor);
    assert!(!env.other_notes().join("kept.md").exists());
    env.type_text(&editor, "x");
    assert_eq!(
        env.text(&editor),
        format!("x{SOURCE_TEXT}"),
        "typing works again"
    );
}

#[gpui::test]
async fn a_failed_verify_removes_the_copy_and_leaves_the_source(cx: &mut TestAppContext) {
    let mut env = setup(cx, two_projects()).await;
    let (source, editor) = env.open_source().await;
    env.set_note_ops(|ops| {
        ops.copy = Arc::new(|src_dir, rel, dst_dir, name| {
            copy_note_as_with(src_dir, rel, dst_dir, name, &corrupt_readback)
        })
    });

    env.transfer_to(Purpose::Copy, "payroll", "kept");
    env.wait_until("the failure", |env| {
        env.has_message_starting("Not copied: ")
    })
    .await;

    assert!(
        env.messages()
            .iter()
            .any(|line| line.contains("differs from its source")),
        "the message says why: {:?}",
        env.messages()
    );
    assert_eq!(
        file_names(&env.other_notes()),
        Vec::<String>::new(),
        "the copy that differed is removed"
    );
    env.assert_source_untouched(&source, &editor);
}

#[gpui::test]
async fn a_move_across_disks_keeps_the_note_in_one_place_at_every_moment(cx: &mut TestAppContext) {
    let mut env = setup(cx, two_projects()).await;
    let (source, editor) = env.open_source().await;
    let target = env.other_notes().join("draft.md");

    // The copy fails its check: the source stays and the copy goes.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let failing = recording_cross_disk_move(seen.clone(), true);
    env.set_note_ops(|ops| ops.moves = failing);
    env.transfer_to(Purpose::Move, "payroll", "");
    env.wait_until("the failure", |env| env.has_message_starting("Not moved: "))
        .await;
    assert_eq!(
        *seen.lock(),
        [(true, true)],
        "the source was there while the copy was checked"
    );
    assert!(!target.exists(), "the copy that differed is removed");
    env.assert_source_untouched(&source, &editor);

    // The copy checks out: only then is the source removed.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let verified = recording_cross_disk_move(seen.clone(), false);
    env.set_note_ops(|ops| ops.moves = verified);
    env.transfer_to(Purpose::Move, "payroll", "");
    let done = moved_message("draft", OTHER_TITLE, "draft");
    env.wait_until("the move", |env| env.messages().contains(&done))
        .await;
    assert_eq!(
        *seen.lock(),
        [(true, true)],
        "the source was there until the copy was verified"
    );
    assert!(!source.exists(), "the source is removed after the check");
    assert_eq!(fs::read_to_string(&target).unwrap(), SOURCE_TEXT);
    assert_eq!(
        mtime_of(&target),
        pinned_mtime(),
        "the move keeps the mtime"
    );
}

#[gpui::test]
async fn an_unsaved_source_is_saved_first_and_the_move_has_the_saved_text(cx: &mut TestAppContext) {
    let mut env = setup(cx, two_projects()).await;
    let (source, editor) = env.open_source().await;
    env.type_text(&editor, "typed ");
    let buffer = env.buffer(&editor);
    assert!(env.cx.read(|cx| buffer.read(cx).is_dirty()));
    let expected = format!("typed {SOURCE_TEXT}");

    env.transfer_to(Purpose::Move, "payroll", "");
    let done = moved_message("draft", OTHER_TITLE, "draft");
    env.wait_until("the move", |env| env.messages().contains(&done))
        .await;

    assert!(
        !env.messages().iter().any(|line| line.starts_with("Save ")),
        "never refused with a request to save first"
    );
    let target = env.other_notes().join("draft.md");
    assert_eq!(fs::read_to_string(&target).unwrap(), expected);
    assert!(!source.exists());
    let moved = env.active_editor().expect("the moved note is shown");
    assert_eq!(env.text(&moved), expected);
}

#[gpui::test]
async fn a_taken_target_name_is_refused_and_the_source_is_unchanged(cx: &mut TestAppContext) {
    let mut env = setup(cx, two_projects()).await;
    let (source, editor) = env.open_source().await;
    let taken = create_named_note(&env.other_dir(), "Plan", "theirs\n", None).unwrap();

    env.transfer_to(Purpose::Move, "payroll", "plan");
    assert_eq!(
        env.prompt().as_deref(),
        Some(NAME_PROMPT),
        "a taken name keeps the session open"
    );
    env.cancel();
    env.assert_source_untouched(&source, &editor);

    // A name taken after the session checked it is refused by the move itself.
    let (src_dir, dst_dir) = (env.source_dir(), env.other_dir());
    let error = transfer(
        &NoteOps::default(),
        Purpose::Move,
        &src_dir,
        "draft.md",
        &dst_dir,
        "PLAN",
    )
    .expect_err("the name is taken");
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    let error = transfer(
        &NoteOps::default(),
        Purpose::Copy,
        &src_dir,
        "draft.md",
        &dst_dir,
        "plan",
    )
    .expect_err("the name is taken");
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read_to_string(&taken).unwrap(), "theirs\n");
    assert_eq!(file_names(&env.other_notes()), ["Plan.md"]);
    env.assert_source_untouched(&source, &editor);
}

#[gpui::test]
async fn after_a_move_the_tab_shows_the_note_at_its_new_path_with_its_cursor(
    cx: &mut TestAppContext,
) {
    let mut env = setup(cx, two_projects()).await;
    env.scratch_tab("*left*", "");
    let (source, editor) = env.open_source().await;
    env.set_cursor(&editor, 7);
    let source_scope = env.scope_of(PROJECT_TITLE);
    let target_scope = env.scope_of(OTHER_TITLE);
    let kv = env.cx.update(|_, cx| KeyValueStore::global(cx));
    let entry = bongos_notes_model::scan(&env.source_dir())
        .entries
        .into_iter()
        .find(|entry| entry.path.ends_with("draft.md"))
        .expect("the note is listed");
    bongos_notes::list::write_last_opened(&kv, &source_scope, &entry)
        .await
        .unwrap();
    let tabs_before = env.tabs();
    assert_eq!(tabs_before.len(), 2);

    env.cx.dispatch_action(notes::MoveToOtherProject);
    env.cx.run_until_parked();
    assert_eq!(env.prompt().as_deref(), Some(WHERE_PROMPT));
    assert_eq!(
        env.rows(),
        [OTHER_TITLE, MAKE_PROJECT],
        "a move leaves out the note's own project"
    );
    env.pick("payroll");
    env.answer("moved");
    let done = moved_message("draft", OTHER_TITLE, "moved");
    env.wait_until("the move and its tab", |env| {
        env.messages().contains(&done) && env.active_editor().is_some_and(|active| active != editor)
    })
    .await;

    let new_path = env.other_notes().join("moved.md");
    assert!(!source.exists());
    assert_eq!(fs::read_to_string(&new_path).unwrap(), SOURCE_TEXT);
    let tabs = env.tabs();
    assert_eq!(tabs.len(), 2, "the old tab closed: {tabs:?}");
    assert_eq!(tabs[0], "*left*");
    assert!(
        tabs[1].ends_with("moved.md"),
        "the note kept its tab: {tabs:?}"
    );
    let moved = env.active_editor().unwrap();
    assert_eq!(env.text(&moved), SOURCE_TEXT);
    assert_eq!(env.cursor(&moved), 7);
    assert!(!env.read_only(&moved));
    let moved_buffer = env.buffer(&moved);
    let shown = env.cx.read(|cx| {
        let file = moved_buffer.read(cx).file().expect("a file buffer").clone();
        file.as_local().map(|file| file.abs_path(cx))
    });
    assert_eq!(shown, Some(new_path));
    env.wait_until("the last-opened record to follow", |env| {
        let kv = env.cx.update(|_, cx| KeyValueStore::global(cx));
        bongos_notes::list::read_last_opened(&kv, &target_scope.id).as_deref() == Some("moved.md")
            && bongos_notes::list::read_last_opened(&kv, &source_scope.id).is_none()
    })
    .await;
}

#[gpui::test]
async fn a_move_that_fails_after_the_note_moved_lets_the_tab_follow_with_a_warning(
    cx: &mut TestAppContext,
) {
    let mut env = setup(cx, two_projects()).await;
    let (source, editor) = env.open_source().await;
    env.set_cursor(&editor, 7);
    // The note moves, then a later step (its sidecars or the source's default) fails.
    env.set_note_ops(|ops| {
        ops.moves = Arc::new(|src_dir, rel, dst_dir, name| {
            move_note_as(src_dir, rel, dst_dir, name)?;
            Err(io::Error::other("a sidecar could not be moved"))
        })
    });

    env.transfer_to(Purpose::Move, "payroll", "moved");
    let warned = moved_with_warning_message(
        "draft",
        OTHER_TITLE,
        "moved",
        "a sidecar could not be moved",
    );
    env.wait_until("the warning and the tab", |env| {
        env.messages().contains(&warned)
            && env.active_editor().is_some_and(|active| active != editor)
    })
    .await;

    assert!(
        !env.has_message_starting("Not moved: "),
        "the move is not reported as failed: {:?}",
        env.messages()
    );
    let new_path = env.other_notes().join("moved.md");
    assert!(!source.exists(), "the old path is not recreated");
    assert_eq!(fs::read_to_string(&new_path).unwrap(), SOURCE_TEXT);
    let moved = env.active_editor().unwrap();
    assert_eq!(env.text(&moved), SOURCE_TEXT);
    assert_eq!(env.cursor(&moved), 7);
    assert!(!env.read_only(&moved));
    let moved_buffer = env.buffer(&moved);
    let shown = env.cx.read(|cx| {
        let file = moved_buffer.read(cx).file().expect("a file buffer").clone();
        file.as_local().map(|file| file.abs_path(cx))
    });
    assert_eq!(shown, Some(new_path));
    assert_eq!(env.tabs().len(), 1, "the old tab closed: {:?}", env.tabs());
}

#[gpui::test]
async fn the_commands_are_hidden_while_the_setting_is_off_and_listed_when_on(
    cx: &mut TestAppContext,
) {
    let mut env = setup(cx, Options::default()).await;
    let gated = env.cx.read(gated_action_types);
    for action_type in [
        std::any::TypeId::of::<bongos_work::project::SetUp>(),
        std::any::TypeId::of::<notes::CopyToOtherProject>(),
        std::any::TypeId::of::<notes::MoveToOtherProject>(),
    ] {
        assert!(gated.contains(&action_type));
    }
    assert_eq!(gated.len(), 3);
    assert_eq!(
        notes::CopyToOtherProject.name(),
        "notes::CopyToOtherProject"
    );
    assert_eq!(
        notes::MoveToOtherProject.name(),
        "notes::MoveToOtherProject"
    );

    assert!(env.hidden(&notes::CopyToOtherProject));
    assert!(env.hidden(&notes::MoveToOtherProject));
    env.set_save_flow_setting(true);
    assert!(!env.hidden(&notes::CopyToOtherProject));
    assert!(!env.hidden(&notes::MoveToOtherProject));
    env.set_save_flow_setting(false);
    assert!(env.hidden(&notes::CopyToOtherProject));
    assert!(env.hidden(&notes::MoveToOtherProject));
}

#[gpui::test]
async fn the_four_save_flow_commands_are_listed_with_the_default_setting(cx: &mut TestAppContext) {
    let mut env = setup(cx, Options::default()).await;
    env.cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.scratch_buffers.get_or_insert_default().save_flow = None;
            });
        });
    });
    env.cx.run_until_parked();
    for name in [
        "notes::CopyToOtherProject",
        "notes::MoveToOtherProject",
        "project::SetUp",
        "scratch::Rename",
    ] {
        let action = env
            .cx
            .update(|_, cx| cx.build_action(name, None))
            .unwrap_or_else(|error| panic!("{name} is not a registered action: {error}"));
        assert!(
            !env.hidden(action.as_ref()),
            "{name} is hidden from the command palette with the default settings"
        );
    }
}
