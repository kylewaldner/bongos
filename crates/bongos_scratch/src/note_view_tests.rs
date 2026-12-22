//! Tests of the note tab and `scratch: new` in a workspace, driven by the test executor's clock:
//! the new tab and its file, the title, no prompts, undo across an autosave, the undo tree, the
//! opened date, the removal of an emptied note, the save key and the commands that look for an
//! editor.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use bongos_minibuffer::minibuffer_for_window;
use bongos_scratch_model::{Index, IndexEntry};
use chrono::{DateTime, TimeZone as _, Utc};
use editor::actions::{Redo, Undo};
use editor::{Editor, MultiBufferOffset, SelectionEffects};
use gpui::{
    BorrowAppContext as _, Entity, Focusable as _, KeyBinding, TestAppContext, VisualTestContext,
    WindowHandle,
};
use language::{Buffer, Language, LanguageConfig, LanguageRegistry, Point};
use parking_lot::Mutex;
use project::Project;
use settings::SettingsStore;
use tempfile::TempDir;
use workspace::item::Item as _;
use workspace::{AppState, CloseIntent, MultiWorkspace, Pane, Workspace};
use zed_actions::minibuffer;

use crate::{
    NOT_REMOVED_PREFIX, NoteId, NoteView, ScratchClock, ScratchDirs, ScratchNotes,
    ScratchNotesEvent, UNTITLED_NOTE, init_notes, open_note, scratch,
};

pub(crate) const DELAY: Duration = Duration::from_millis(1000);

/// A clock the test sets: the dates written to the index.
pub(crate) struct TestClock(pub(crate) Mutex<DateTime<Utc>>);

impl ScratchClock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock()
    }
}

pub(crate) fn at(hour: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, 4, hour, 0, 0).unwrap()
}

/// The Markdown language with the app's own configuration.
fn markdown_language() -> Arc<Language> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../grammars/src/markdown/config.toml"
    );
    let config = LanguageConfig::load(path).expect("the markdown config loads");
    Arc::new(Language::new(config, None))
}

fn set_scratch_settings(json: &str, cx: &mut gpui::App) {
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.set_user_settings(json, cx).result().unwrap();
    });
}

pub(crate) struct Env {
    pub(crate) notes: Entity<ScratchNotes>,
    pub(crate) dirs: ScratchDirs,
    pub(crate) clock: Arc<TestClock>,
    pub(crate) workspace: Entity<Workspace>,
    pub(crate) events: Rc<RefCell<Vec<ScratchNotesEvent>>>,
    pub(crate) cx: VisualTestContext,
    pub(crate) _dir: TempDir,
}

/// Scratch notes on over a fresh temp folder, in a workspace window with the markdown, navigation
/// and undo tree commands, `ctrl-x ctrl-s` bound to save.
pub(crate) async fn setup(cx: &mut TestAppContext) -> Env {
    let dir = tempfile::tempdir().expect("a temp dir");
    let dirs = ScratchDirs::new(dir.path().join("scratch"));
    let clock = Arc::new(TestClock(Mutex::new(at(9))));
    let (app_state, notes) = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        command_palette_hooks::init(cx);
        bongos_emacs::init(cx);
        bongos_minibuffer::init(cx);
        bongos_prompts::init(cx);
        bongos_markdown::init(cx);
        bongos_navigation::init(cx);
        bongos_undo_tree::init(cx);
        crate::init(cx);
        set_scratch_settings(r#"{ "scratch": { "enabled": true } }"#, cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![bongos_navigation::lines::HOST.to_string()]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
        cx.bind_keys([KeyBinding::new(
            "ctrl-x ctrl-s",
            workspace::Save { save_intent: None },
            None,
        )]);
        let languages = Arc::new(LanguageRegistry::test(cx.background_executor().clone()));
        languages.add(markdown_language());
        let notes = init_notes(dirs.clone(), clock.clone(), languages, cx);
        (app_state, notes)
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        crate::register(workspace);
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    let events = Rc::new(RefCell::new(Vec::new()));
    let sink = events.clone();
    cx.update(|_, cx| {
        cx.subscribe(&notes, move |_, event, _| {
            sink.borrow_mut().push(event.clone())
        })
        .detach()
    });
    Env {
        notes,
        dirs,
        clock,
        workspace,
        events,
        cx,
        _dir: dir,
    }
}

impl Env {
    /// Runs `scratch: new` and returns the tab it opened.
    pub(crate) fn new_note(&mut self) -> Entity<NoteView> {
        self.cx.dispatch_action(scratch::New);
        self.cx.run_until_parked();
        self.active_note().expect("the active item is a note tab")
    }

    pub(crate) fn active_note(&mut self) -> Option<Entity<NoteView>> {
        self.cx.read(|cx| {
            self.workspace
                .read(cx)
                .active_item(cx)?
                .downcast::<NoteView>()
        })
    }

    pub(crate) fn active_pane(&mut self) -> Entity<Pane> {
        self.cx
            .read(|cx| self.workspace.read(cx).active_pane().clone())
    }

    pub(crate) fn id(&mut self, view: &Entity<NoteView>) -> NoteId {
        self.cx.read(|cx| view.read(cx).id().clone())
    }

    pub(crate) fn editor(&mut self, view: &Entity<NoteView>) -> Entity<Editor> {
        self.cx.read(|cx| view.read(cx).editor().clone())
    }

    pub(crate) fn buffer(&mut self, view: &Entity<NoteView>) -> Entity<Buffer> {
        let editor = self.editor(view);
        self.cx.read(|cx| {
            editor
                .read(cx)
                .buffer()
                .read(cx)
                .as_singleton()
                .expect("a note is one buffer")
        })
    }

    pub(crate) fn type_text(&mut self, view: &Entity<NoteView>, text: &str) {
        let editor = self.editor(view);
        editor.update_in(&mut self.cx, |editor, window, cx| {
            editor.handle_input(text, window, cx)
        });
        self.cx.run_until_parked();
    }

    pub(crate) fn clear(&mut self, view: &Entity<NoteView>) {
        let buffer = self.buffer(view);
        buffer.update(&mut self.cx, |buffer, cx| {
            let end = buffer.len();
            buffer.edit([(0..end, "")], None, cx);
        });
        self.cx.run_until_parked();
    }

    pub(crate) fn text(&mut self, view: &Entity<NoteView>) -> String {
        let buffer = self.buffer(view);
        self.cx.read(|cx| buffer.read(cx).text())
    }

    pub(crate) fn advance(&mut self, duration: Duration) {
        self.cx.executor().advance_clock(duration);
        self.cx.run_until_parked();
    }

    pub(crate) fn tab_text(&mut self, view: &Entity<NoteView>) -> String {
        self.cx
            .read(|cx| view.read(cx).tab_content_text(0, cx).to_string())
    }

    pub(crate) fn file(&self, id: &NoteId) -> Option<String> {
        std::fs::read_to_string(self.dirs.note_path(id)).ok()
    }

    pub(crate) fn entry(&self, id: &NoteId) -> Option<IndexEntry> {
        let bytes = std::fs::read(self.dirs.index_path()).ok()?;
        let index = Index::parse(&bytes).expect("the index parses");
        index.notes.get(id).cloned()
    }

    /// The echo area's lines, newest first.
    pub(crate) fn echoed(&mut self) -> Vec<String> {
        let strip = self
            .cx
            .update(|window, cx| minibuffer_for_window(window.window_handle(), cx))
            .expect("the window has a strip");
        strip.read_with(&self.cx, |strip, _| {
            strip
                .messages()
                .into_iter()
                .map(|line| line.text.to_string())
                .collect()
        })
    }

    /// Closes `view`'s tab as `C-x k` does and checks that nothing asks. The handle is given up,
    /// so the closed tab is dropped as it is in the app.
    pub(crate) async fn close(&mut self, view: Entity<NoteView>) {
        let pane = self
            .cx
            .read(|cx| self.workspace.read(cx).pane_for(&view))
            .expect("the tab is in a pane");
        let item_id = view.entity_id();
        drop(view);
        let closing = pane.update_in(&mut self.cx, |pane, window, cx| {
            pane.close_item_by_id(item_id, workspace::SaveIntent::Close, window, cx)
        });
        self.cx.run_until_parked();
        assert!(!self.cx.has_pending_prompt(), "closing a note never asks");
        closing.await.expect("the tab closes");
        self.cx.run_until_parked();
    }

    pub(crate) fn is_open(&mut self, id: &NoteId) -> bool {
        self.notes.read_with(&self.cx, |notes, _| notes.is_open(id))
    }
}

#[gpui::test]
async fn scratch_new_opens_a_focused_editor_and_no_file(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let view = env.new_note();
    let id = env.id(&view);
    let editor = env.editor(&view);
    assert!(
        env.cx
            .update(|window, cx| editor.focus_handle(cx).is_focused(window)),
        "the note's editor has the focus"
    );
    assert!(env.cx.read(|cx| editor.read(cx).mode().is_full()));
    assert_eq!(env.file(&id), None);
    assert!(!env.dirs.note_path(&id).exists());
    assert_eq!(env.entry(&id), None);
    assert!(env.echoed().is_empty(), "nothing is echoed");

    let acting = env.cx.read(|cx| {
        env.workspace
            .read(cx)
            .active_item(cx)
            .and_then(|item| item.act_as::<Editor>(cx))
    });
    assert_eq!(acting, Some(editor), "the tab acts as its editor");
}

#[gpui::test]
async fn the_first_text_creates_the_file_and_entry_after_the_delay(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let view = env.new_note();
    let id = env.id(&view);
    env.advance(DELAY * 3);
    assert_eq!(env.file(&id), None, "an untouched note gets no file");

    *env.clock.0.lock() = at(10);
    env.type_text(&view, "milk");
    env.advance(DELAY - Duration::from_millis(1));
    assert_eq!(env.file(&id), None, "nothing is written before the delay");
    assert_eq!(env.entry(&id), None);

    env.advance(Duration::from_millis(1));
    assert_eq!(env.file(&id).as_deref(), Some("milk"));
    let entry = env.entry(&id).expect("the note has an entry");
    assert_eq!(entry.created, at(10));
    assert_eq!(entry.modified, at(10));
    assert_eq!(entry.opened, Some(at(10)), "the first write opens the note");
    assert_eq!(entry.title, "milk");
}

#[gpui::test]
async fn the_tab_reads_untitled_note_then_the_first_line(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let view = env.new_note();
    assert_eq!(env.tab_text(&view), UNTITLED_NOTE);
    assert_eq!(UNTITLED_NOTE, "Untitled note");

    env.type_text(&view, "  \n");
    assert_eq!(
        env.tab_text(&view),
        UNTITLED_NOTE,
        "whitespace has no title"
    );
    env.type_text(&view, "# Shopping list\nmilk");
    assert_eq!(env.tab_text(&view), "Shopping list");
    env.clear(&view);
    assert_eq!(env.tab_text(&view), UNTITLED_NOTE);
}

#[gpui::test]
async fn closing_and_quitting_after_typing_raise_no_prompt(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let first = env.new_note();
    let first_id = env.id(&first);
    env.type_text(&first, "close me");
    assert!(!env.cx.read(|cx| first.read(cx).is_dirty(cx)));
    env.close(first).await;
    assert_eq!(
        env.file(&first_id).as_deref(),
        Some("close me"),
        "closing the last tab writes the note"
    );
    assert!(!env.is_open(&first_id));

    let second = env.new_note();
    let second_id = env.id(&second);
    env.type_text(&second, "quit with me");
    let quitting = env
        .workspace
        .update_in(&mut env.cx, |workspace, window, cx| {
            workspace.prepare_to_close(CloseIntent::Quit, window, cx)
        });
    env.cx.run_until_parked();
    assert!(!env.cx.has_pending_prompt(), "quitting never asks");
    assert!(quitting.await.expect("quitting is allowed"));
    env.cx.cx.update(|cx| cx.shutdown());
    assert_eq!(env.file(&second_id).as_deref(), Some("quit with me"));
}

/// Runs one edit script in a new note and returns the text after each step and the number of
/// undo nodes at the end. The clock moves the same way in every run.
fn edit_script(env: &mut Env) -> (Vec<String>, usize, NoteId) {
    let view = env.new_note();
    let id = env.id(&view);
    let buffer = env.buffer(&view);
    buffer.update(&mut env.cx, |buffer, _| {
        buffer.set_group_interval(Duration::ZERO)
    });
    let editor = env.editor(&view);
    let mut states = Vec::new();
    env.type_text(&view, "alpha");
    env.type_text(&view, " beta");
    states.push(env.text(&view));
    env.advance(DELAY);
    states.push(env.text(&view));
    env.type_text(&view, " gamma");
    states.push(env.text(&view));
    for step in [
        "undo", "undo", "redo", "undo", "undo", "redo", "redo", "redo",
    ] {
        editor.update_in(&mut env.cx, |editor, window, cx| {
            if step == "undo" {
                editor.undo(&Undo, window, cx)
            } else {
                editor.redo(&Redo, window, cx)
            }
        });
        env.cx.run_until_parked();
        states.push(env.text(&view));
    }
    env.type_text(&view, " delta");
    states.push(env.text(&view));
    let nodes = env.cx.read(|cx| buffer.read(cx).undo_tree().len());
    (states, nodes, id)
}

#[gpui::test]
async fn undo_and_redo_after_an_autosave_match_a_run_without_it(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let (with_save, nodes_with_save, saved_id) = edit_script(&mut env);
    assert!(
        env.file(&saved_id).is_some(),
        "the first run wrote during the script"
    );

    // The second run's delay is longer than the whole script: it never writes.
    env.cx.update(|_, cx| {
        set_scratch_settings(
            r#"{ "scratch": { "enabled": true, "autosave_delay": 10000 } }"#,
            cx,
        )
    });
    let (without_save, nodes_without_save, unsaved_id) = edit_script(&mut env);
    assert_eq!(env.file(&unsaved_id), None, "the second run never wrote");

    assert_eq!(with_save, without_save);
    assert_eq!(nodes_with_save, nodes_without_save);
    assert_eq!(
        with_save,
        vec![
            "alpha beta",
            "alpha beta",
            "alpha beta gamma",
            "alpha beta",
            "alpha",
            "alpha beta",
            "alpha",
            "",
            "alpha",
            "alpha beta",
            "alpha beta gamma",
            "alpha beta gamma delta",
        ]
    );
}

#[gpui::test]
async fn the_undo_tree_opens_beside_a_note_with_its_history(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let view = env.new_note();
    let buffer = env.buffer(&view);
    buffer.update(&mut env.cx, |buffer, _| {
        buffer.set_group_interval(Duration::ZERO)
    });
    env.type_text(&view, "one ");
    env.type_text(&view, "two ");
    let note_pane = env.active_pane();

    env.cx.dispatch_action(bongos_undo_tree::actions::Vundo);
    env.cx.run_until_parked();
    let panels: Vec<_> = env.cx.read(|cx| {
        env.workspace
            .read(cx)
            .panes()
            .iter()
            .flat_map(|pane| {
                pane.read(cx)
                    .items_of_type::<bongos_undo_tree::panel::UndoTreePanel>()
                    .map(|panel| (pane.clone(), panel))
                    .collect::<Vec<_>>()
            })
            .collect()
    });
    let [(panel_pane, panel)] = panels.as_slice() else {
        panic!("one undo tree panel opens, got {}", panels.len());
    };
    assert_ne!(*panel_pane, note_pane, "the tree opens beside the note");
    let (buffer_id, tree_nodes) = env.cx.read(|cx| {
        let panel = panel.read(cx);
        (panel.buffer_id(), panel.tree().shape.nodes.len())
    });
    assert_eq!(buffer_id, buffer.entity_id());
    let history_nodes = env.cx.read(|cx| buffer.read(cx).undo_tree().len());
    assert_eq!(tree_nodes, history_nodes);
    assert_eq!(history_nodes, 3, "the root and two edits");
    assert!(
        !env.echoed()
            .iter()
            .any(|line| line == bongos_undo_tree::preview::NEEDS_SINGLE_BUFFER_MESSAGE)
    );
}

#[gpui::test]
async fn open_note_sets_opened_and_leaves_the_file_alone(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let view = env.new_note();
    let id = env.id(&view);
    env.type_text(&view, "keep my bytes");
    env.advance(DELAY);
    env.close(view).await;
    let path = env.dirs.note_path(&id);
    let bytes = std::fs::read(&path).expect("the note has a file");
    let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
    let before = env.entry(&id).expect("the note has an entry");
    assert_eq!(before.opened, Some(at(9)));

    *env.clock.0.lock() = at(11);
    let pane = env.active_pane();
    let opening = env
        .workspace
        .update_in(&mut env.cx, |workspace, window, cx| {
            open_note(workspace, pane.clone(), id.clone(), window, cx)
        });
    env.cx.run_until_parked();
    let opened = opening.await.expect("the note opens");
    assert_eq!(env.active_note(), Some(opened.clone()));
    assert_eq!(env.text(&opened), "keep my bytes");

    let after = env.entry(&id).expect("the entry stays");
    assert_eq!(after.opened, Some(at(11)));
    assert_eq!(after.modified, before.modified);
    assert_eq!(after.created, before.created);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), mtime);

    // Activating the tab the note already has is not an opening.
    let other = env.new_note();
    assert_eq!(env.active_note(), Some(other));
    *env.clock.0.lock() = at(12);
    let activating = env
        .workspace
        .update_in(&mut env.cx, |workspace, window, cx| {
            open_note(workspace, pane.clone(), id.clone(), window, cx)
        });
    env.cx.run_until_parked();
    let activated = activating.await.expect("the tab activates");
    assert_eq!(activated, opened, "the existing tab is reused");
    assert_eq!(env.active_note(), Some(opened));
    assert_eq!(env.entry(&id).unwrap().opened, Some(at(11)));
}

#[gpui::test]
async fn closing_an_emptied_note_removes_its_file_and_entry(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let view = env.new_note();
    let id = env.id(&view);
    env.type_text(&view, "short lived");
    env.advance(DELAY);
    assert!(env.file(&id).is_some());
    assert!(env.entry(&id).is_some());

    // A second tab of the note closes on its own; the note stays.
    let other_pane = env
        .workspace
        .update_in(&mut env.cx, |workspace, window, cx| {
            let pane = workspace.active_pane().clone();
            workspace.split_pane(pane, workspace::SplitDirection::Right, window, cx)
        });
    let opening = env
        .workspace
        .update_in(&mut env.cx, |workspace, window, cx| {
            open_note(workspace, other_pane, id.clone(), window, cx)
        });
    env.cx.run_until_parked();
    let second = opening.await.expect("a second tab opens");
    assert_ne!(second, view);
    env.clear(&view);
    env.close(second).await;
    assert!(env.is_open(&id), "one tab is left, the note stays open");
    assert!(env.dirs.note_path(&id).exists());

    env.close(view).await;
    assert!(!env.dirs.note_path(&id).exists(), "the file is removed");
    assert_eq!(env.entry(&id), None, "the entry is removed");
    assert!(!env.is_open(&id));

    // A removal that fails echoes and keeps the file.
    let failing = env.new_note();
    let failing_id = env.id(&failing);
    env.type_text(&failing, "stays on disk");
    env.advance(DELAY);
    env.notes
        .read_with(&env.cx, |notes, _| notes.fail_writes(Some("disk full")));
    env.clear(&failing);
    env.close(failing).await;
    let message = format!("{NOT_REMOVED_PREFIX}disk full");
    assert_eq!(env.echoed().first(), Some(&message));
    assert!(env.events.borrow().iter().any(|event| matches!(
        event,
        ScratchNotesEvent::NotSaved { message: sent, .. } if *sent == message
    )));
    assert_eq!(env.file(&failing_id).as_deref(), Some("stays on disk"));
    assert!(env.entry(&failing_id).is_some());
    assert!(!env.is_open(&failing_id));
}

#[gpui::test]
async fn closing_a_whitespace_only_note_removes_its_file_and_entry(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let view = env.new_note();
    let id = env.id(&view);
    env.type_text(&view, "soon blank");
    env.advance(DELAY);
    assert!(env.entry(&id).is_some());

    let buffer = env.buffer(&view);
    buffer.update(&mut env.cx, |buffer, cx| {
        let end = buffer.len();
        buffer.edit([(0..end, "  \n\t\n")], None, cx);
    });
    env.cx.run_until_parked();
    drop(buffer);
    assert_eq!(env.text(&view), "  \n\t\n", "the note is not empty");
    env.close(view).await;
    assert!(!env.dirs.note_path(&id).exists(), "the file is removed");
    assert_eq!(env.entry(&id), None, "the entry is removed");
    assert!(!env.is_open(&id));
}

#[gpui::test]
async fn closing_an_untouched_new_note_leaves_nothing(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let view = env.new_note();
    let id = env.id(&view);
    env.close(view).await;
    env.advance(DELAY * 3);
    assert!(!env.dirs.note_path(&id).exists(), "no file");
    assert_eq!(env.entry(&id), None, "no entry");
    assert!(!env.is_open(&id));
    assert!(env.echoed().is_empty(), "nothing is echoed");
}

#[gpui::test]
async fn save_flushes_the_note_with_no_prompt(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let view = env.new_note();
    let id = env.id(&view);
    env.type_text(&view, "saved by hand");
    assert_eq!(env.file(&id), None);

    env.cx.simulate_keystrokes("ctrl-x ctrl-s");
    env.cx.run_until_parked();
    assert!(!env.cx.has_pending_prompt(), "saving never asks");
    assert_eq!(
        env.file(&id).as_deref(),
        Some("saved by hand"),
        "the save writes at once, before the delay"
    );
    assert!(!env.notes.read_with(&env.cx, |notes, _| notes.pending(&id)));
    assert_eq!(env.active_note(), Some(view));
}

#[gpui::test]
async fn markdown_commands_and_search_buffer_lines_work_on_a_note(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let view = env.new_note();
    env.type_text(&view, "\nalpha\n  gamma");
    let editor = env.editor(&view);
    let buffer = env.buffer(&view);
    assert!(
        env.cx
            .read(|cx| bongos_markdown::is_attached(editor.read(cx))),
        "a note gets the markdown addon"
    );

    let before = env
        .cx
        .read(|cx| bongos_markdown::mode_for_buffer(&buffer, cx));
    env.cx
        .dispatch_action(bongos_markdown::markdown::ToggleLiveView);
    env.cx.run_until_parked();
    let after = env
        .cx
        .read(|cx| bongos_markdown::mode_for_buffer(&buffer, cx));
    assert_ne!(before, after, "the toggle changed the note's mode");
    assert!(
        !env.echoed()
            .iter()
            .any(|line| line == bongos_markdown::NOT_MARKDOWN)
    );

    editor.update_in(&mut env.cx, |editor, window, cx| {
        editor.change_selections(SelectionEffects::no_scroll(), window, cx, |selections| {
            selections.select_ranges([MultiBufferOffset(0)..MultiBufferOffset(0)])
        });
    });
    env.cx
        .dispatch_action(bongos_navigation::actions::SearchBufferLines);
    env.cx.run_until_parked();
    assert!(
        !env.echoed()
            .iter()
            .any(|line| line == bongos_navigation::lines::NO_EDITOR)
    );
    env.cx.dispatch_action(minibuffer::SelectNext);
    env.cx.run_until_parked();
    env.cx.dispatch_action(minibuffer::SelectNext);
    env.cx.run_until_parked();
    env.cx.dispatch_action(minibuffer::Confirm);
    env.cx.run_until_parked();
    let cursor = editor.update(&mut env.cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        editor.selections.newest::<Point>(&snapshot).head()
    });
    assert_eq!(cursor, Point::new(2, 2), "RET went to the third line");
}

#[gpui::test]
async fn a_note_tab_reports_notes_mode(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let view = env.new_note();
    let mode = env.cx.read(|cx| {
        workspace::item::ItemHandle::major_mode(&view, cx)
            .as_str()
            .to_string()
    });
    assert_eq!(mode, "notes-mode");
}

#[gpui::test]
async fn a_closed_notes_record_names_it_and_restores_its_text(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    let view = env.new_note();
    let id = env.id(&view);
    env.type_text(&view, "saved words");
    env.advance(DELAY);
    let record = env.cx.read(|cx| {
        let item: &dyn workspace::item::ItemHandle = &view;
        let payload = crate::note_view::note_record(item, cx);
        bongos_buffers_model::RestoreRecord::Item {
            kind: workspace::item::ItemHandle::major_mode(&view, cx)
                .as_str()
                .to_string(),
            payload: payload.expect("a note records"),
        }
    });
    let bongos_buffers_model::RestoreRecord::Item { kind, payload } = &record else {
        unreachable!()
    };
    assert_eq!(kind, "notes-mode");
    assert_eq!(payload["note"].as_str(), Some(id.as_str()));
    env.close(view).await;

    let workspace = env.workspace.clone();
    let restoring = env.cx.update(|window, cx| {
        bongos_buffers::kinds::item::restore_item(&record, &workspace, window, cx)
    });
    env.cx.run_until_parked();
    let restored = restoring.await.expect("the note restores");
    let restored = restored
        .downcast::<NoteView>()
        .expect("a note tab comes back");
    assert_eq!(env.id(&restored), id);
    assert_eq!(env.text(&restored), "saved words");
}

#[gpui::test]
async fn a_hidden_note_buffer_records_what_its_restorer_rebuilds(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    env.cx.update(|_, cx| {
        bongos_buffers_core::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.buffers.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    let view = env.new_note();
    let id = env.id(&view);
    env.type_text(&view, "hidden words");
    env.advance(DELAY);
    env.close(view.clone()).await;

    // The record the session saves of a hidden note buffer, as the registry gives it.
    let workspace = env.workspace.clone();
    let record = env.cx.update(|_, cx| {
        let buffer = bongos_buffers::kinds::item::register_hidden(&workspace, Box::new(view), cx)
            .expect("the note registers");
        bongos_buffers_core::live::LiveBuffers::global(cx)
            .and_then(|registry| registry.read(cx).kind(buffer))
            .and_then(|kind| kind.restore_record(cx))
            .expect("a hidden note records")
    });
    let bongos_buffers_model::RestoreRecord::Item { kind, payload } = &record else {
        panic!("an item record, not {record:?}");
    };
    assert_eq!(kind, crate::note_view::NOTES_MODE);
    assert_eq!(payload["note"].as_str(), Some(id.as_str()));

    // The production restorer is the one registered under that kind.
    let restoring = env.cx.update(|window, cx| {
        bongos_buffers::kinds::item::restore_item(&record, &workspace, window, cx)
    });
    env.cx.run_until_parked();
    let restored = restoring.await.expect("the note restores");
    let restored = restored
        .downcast::<NoteView>()
        .expect("a note tab comes back");
    assert_eq!(env.id(&restored), id);
    assert_eq!(env.text(&restored), "hidden words");
}

#[gpui::test]
async fn the_mode_indicator_shows_notes_mode_in_a_note(cx: &mut TestAppContext) {
    let mut env = setup(cx).await;
    env.cx.update(|_, cx| {
        bongos_buffers_core::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.buffers.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    let indicator = env.cx.update(|window, cx| {
        let indicator = gpui::AppContext::new(cx, bongos_modes::ModeIndicator::new);
        let status_bar = env.workspace.read(cx).status_bar().clone();
        status_bar.update(cx, |status_bar, cx| {
            status_bar.add_right_item(indicator.clone(), window, cx)
        });
        indicator
    });
    let _view = env.new_note();
    env.cx.run_until_parked();
    let text = env
        .cx
        .update(|_, cx| indicator.read(cx).text(cx).map(|text| text.to_string()));
    assert_eq!(text.as_deref(), Some("notes-mode"));
}
