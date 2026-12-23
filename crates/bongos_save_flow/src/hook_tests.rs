//! Tests of the save hook: `C-x C-s` and `C-x C-w` reach the save modal while
//! `scratch_buffers.save_flow` is on, `Save as a file` goes through the pane, and the command
//! palette hides `project: set up` while the setting is off. Each test has its own temporary
//! folders and waits on conditions, never on time.

use bongos_buffers::save::{OTHER_PROJECT_MESSAGE, WRITE_FILE_PROMPT, prompt_for_path};
use command_palette_hooks::CommandPaletteFilter;
use editor::Editor;
use gpui::{AppContext as _, BorrowAppContext as _, Entity, Focusable as _, TestAppContext};
use language::Buffer;
use settings::SettingsStore;
use workspace::ItemHandle;

use super::{Env, FILE, Options, SCRATCH_NOTE, setup};
use crate::WHERE_PROMPT;

fn on() -> Options {
    Options {
        save_flow: true,
        ..Options::default()
    }
}

impl Env {
    /// A scratch buffer `*scratch*` holding `text`, active and focused.
    fn focused_scratch(&mut self, text: &str) -> Entity<Editor> {
        let editor = self.scratch_tab("*scratch*", text);
        self.activate(&editor);
        self.cx
            .update(|window, cx| window.focus(&editor.focus_handle(cx), cx));
        self.cx.run_until_parked();
        editor
    }

    fn keystrokes(&mut self, keystrokes: &str) {
        self.cx.simulate_keystrokes(keystrokes);
        self.cx.run_until_parked();
    }

    fn set_save_flow(&mut self, on: bool) {
        self.cx.update(|_, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.scratch_buffers.get_or_insert_default().save_flow = Some(on);
                });
            });
        });
        self.cx.run_until_parked();
    }

    fn set_up_hidden(&mut self) -> bool {
        self.cx.read(|cx| {
            CommandPaletteFilter::try_global(cx)
                .expect("the palette filter is installed")
                .is_hidden(&bongos_work::project::SetUp)
        })
    }

    /// The pane's side of a save of `editor`: what `prompt_for_path` answers.
    fn ask_pane(
        &mut self,
        editor: &Entity<Editor>,
    ) -> futures::channel::oneshot::Receiver<Option<Vec<std::path::PathBuf>>> {
        let editor = editor.clone();
        self.workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                let item: Box<dyn ItemHandle> = Box::new(editor);
                prompt_for_path(workspace, Some(item.as_ref()), None, window, cx)
            })
            .expect("the scratch save answers for a discardable buffer")
    }

    fn still_scratch(&mut self, editor: &Entity<Editor>, text: &str) {
        assert_eq!(self.text(editor), text);
        assert!(!self.read_only(editor));
        assert_eq!(self.scratch_names(), ["*scratch*"]);
        let buffer = self.buffer(editor);
        self.cx.read(|cx| {
            assert!(buffer.read(cx).file().is_none());
            assert!(buffer.read(cx).is_discardable());
        });
        assert_eq!(self.prompt(), None);
    }
}

#[gpui::test]
async fn with_the_setting_off_the_file_prompt_asks_and_project_set_up_is_hidden(
    cx: &mut TestAppContext,
) {
    let mut env = setup(cx, Options::default()).await;
    let editor = env.focused_scratch("milk\n");
    assert!(env.set_up_hidden());

    env.keystrokes("ctrl-x ctrl-s");
    assert_eq!(env.prompt().as_deref(), Some(WRITE_FILE_PROMPT));
    env.cancel();
    env.keystrokes("ctrl-x ctrl-w");
    assert_eq!(env.prompt().as_deref(), Some(WRITE_FILE_PROMPT));
    env.cancel();
    env.still_scratch(&editor, "milk\n");

    env.set_save_flow(true);
    assert!(!env.set_up_hidden(), "shown while the setting is on");
    env.set_save_flow(false);
    assert!(env.set_up_hidden(), "hidden again when it turns off");
}

#[gpui::test]
async fn with_the_setting_on_save_and_save_as_open_step_one(cx: &mut TestAppContext) {
    let mut env = setup(cx, on()).await;
    let editor = env.focused_scratch("milk\n");
    assert!(!env.set_up_hidden());

    env.keystrokes("ctrl-x ctrl-s");
    assert_eq!(env.prompt().as_deref(), Some(WHERE_PROMPT));
    env.cancel();
    assert_eq!(env.prompt(), None);

    env.keystrokes("ctrl-x ctrl-w");
    assert_eq!(env.prompt().as_deref(), Some(WHERE_PROMPT));
    env.cancel();
    env.still_scratch(&editor, "milk\n");
}

#[gpui::test]
async fn save_as_a_file_then_a_name_makes_a_file_buffer_and_frees_the_name(
    cx: &mut TestAppContext,
) {
    let mut env = setup(cx, on()).await;
    let editor = env.focused_scratch("milk\n");
    let buffer = env.buffer(&editor);
    let path = env.scratch_root.parent().unwrap().join("groceries.txt");

    env.keystrokes("ctrl-x ctrl-s");
    env.pick("fi");
    assert_eq!(env.prompt().as_deref(), Some(WRITE_FILE_PROMPT));
    env.cx.simulate_input(&path.to_string_lossy());
    env.cx.run_until_parked();
    env.cx.dispatch_action(zed_actions::minibuffer::Confirm);
    env.cx.run_until_parked();

    env.wait_until("the buffer to become a file buffer", |env| {
        env.cx.read(|cx| buffer.read(cx).file().is_some()) && env.scratch_names().is_empty()
    })
    .await;
    env.cx.read(|cx| assert!(!buffer.read(cx).is_discardable()));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "milk\n");
    assert_eq!(env.tabs(), ["groceries.txt"]);
    assert_eq!(env.prompt(), None);
    assert!(env.scratch_note_texts().is_empty(), "no note was written");
}

#[gpui::test]
async fn a_note_save_answers_the_pane_with_nothing(cx: &mut TestAppContext) {
    let mut env = setup(cx, on()).await;
    let editor = env.focused_scratch("milk\n");

    let mut answer = env.ask_pane(&editor);
    env.cx.run_until_parked();
    assert_eq!(env.prompt().as_deref(), Some(WHERE_PROMPT));
    assert!(answer.try_recv().unwrap().is_none(), "not answered yet");
    env.pick(SCRATCH_NOTE);
    env.answer("groceries");
    env.wait_until("the note to replace the scratch buffer", |env| {
        env.active_note().is_some()
    })
    .await;

    assert_eq!(
        answer.try_recv().expect("the pane was answered"),
        Some(None),
        "a note is written by the modal, the pane does nothing"
    );
    assert_eq!(env.scratch_note_texts(), ["milk\n"]);
}

#[gpui::test]
async fn a_buffer_of_another_projects_window_echoes_as_before(cx: &mut TestAppContext) {
    let mut env = setup(cx, on()).await;
    let foreign = env.cx.update(|window, cx| {
        let buffer = cx.new(|cx| {
            let mut buffer = Buffer::local("draft", cx);
            buffer.set_discardable(true, cx);
            buffer
        });
        cx.new(|cx| Editor::for_buffer(buffer, None, window, cx))
    });

    let mut answer = env.ask_pane(&foreign);
    env.cx.run_until_parked();

    assert_eq!(answer.try_recv().expect("answered"), Some(None));
    assert_eq!(env.messages(), [OTHER_PROJECT_MESSAGE]);
    assert_eq!(env.prompt(), None, "no modal opened");
}

#[gpui::test]
async fn canceling_the_modal_leaves_the_buffer(cx: &mut TestAppContext) {
    let mut env = setup(cx, on()).await;
    let editor = env.focused_scratch("milk\n");

    env.keystrokes("ctrl-x ctrl-s");
    env.cancel();
    env.still_scratch(&editor, "milk\n");
    assert!(env.messages().is_empty());
}

#[gpui::test]
async fn canceling_the_file_name_leaves_the_buffer(cx: &mut TestAppContext) {
    let mut env = setup(cx, on()).await;
    let editor = env.focused_scratch("milk\n");

    env.keystrokes("ctrl-x ctrl-s");
    env.pick(FILE);
    assert_eq!(env.prompt().as_deref(), Some(WRITE_FILE_PROMPT));
    env.cancel();
    env.still_scratch(&editor, "milk\n");
    assert_eq!(env.tabs(), ["*scratch*"]);
    assert!(env.messages().is_empty());
}
