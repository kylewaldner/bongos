//! Tests of saving a scratch buffer to a file.

use std::{cell::RefCell, path::Path, rc::Rc, sync::Arc};

use anyhow::Result;
use bongos_buffers_core::live;
use bongos_buffers_model::BufferId;
use bongos_minibuffer::SessionView;
use editor::Editor;
use gpui::{
    Action, AppContext as _, BorrowAppContext as _, Entity, Focusable as _, KeyBinding, Task,
    TestAppContext, VisualTestContext, WindowHandle,
};
use language::{Buffer, Language, LanguageConfig, LanguageMatcher};
use project::{Fs, Project};
use serde_json::json;
use settings::SettingsStore;
use workspace::{
    AppState, ItemHandle, MinibufferRouting, MultiWorkspace, Pane, SaveIntent, SplitDirection,
    Workspace,
};
use zed_actions::minibuffer;

use crate::actions::Scratch;
use crate::registry::{ScratchAddon, ScratchBuffers};
use crate::save::{
    OTHER_PROJECT_MESSAGE, OVERWRITE_HOST, WRITE_FILE_HOST, begin_note_write,
    missing_directory_message, prompt_for_path, save_buffer, set_scratch_save_handler,
};

struct World {
    workspace: Entity<Workspace>,
    cx: VisualTestContext,
    messages: Rc<RefCell<Vec<String>>>,
    fs: Arc<dyn Fs>,
}

/// A window on `/root` (with `notes.txt` and an empty directory `sub`) that knows Kotlin, with
/// scratch buffers on, `ctrl-x ctrl-s` bound to save and `ctrl-x ctrl-w` to save as. Messages of
/// the echo area are collected.
async fn setup(cx: &mut TestAppContext) -> World {
    setup_with(cx, &["/root".as_ref()]).await
}

/// [`setup`] with `roots` as the worktrees of the project.
async fn setup_with(cx: &mut TestAppContext, roots: &[&Path]) -> World {
    let params = cx.update(|cx| {
        let params = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        bongos_emacs::init(cx);
        bongos_navigation::init(cx);
        bongos_buffers_core::init(cx);
        crate::init(cx);
        cx.bind_keys([
            KeyBinding::new("ctrl-x ctrl-s", workspace::Save { save_intent: None }, None),
            KeyBinding::new("ctrl-x ctrl-w", workspace::SaveAs, None),
        ]);
        params
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.scratch_buffers.get_or_insert_default().enabled = Some(true);
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![
                    WRITE_FILE_HOST.to_string(),
                    OVERWRITE_HOST.to_string(),
                ]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
    });
    params
        .fs
        .as_fake()
        .insert_tree("/root", json!({ "notes.txt": "notes\n", "sub": {} }))
        .await;
    let project = Project::test(params.fs.clone(), roots.iter().copied(), cx).await;
    project.read_with(cx, |project, _| {
        project.languages().add(Arc::new(Language::new(
            LanguageConfig {
                name: "Kotlin".into(),
                matcher: LanguageMatcher {
                    path_suffixes: vec!["kt".to_string()],
                    ..LanguageMatcher::default()
                },
                ..LanguageConfig::default()
            },
            None,
        )));
    });
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.active_pane().read(cx).focus_handle(cx), cx);
    });
    cx.run_until_parked();
    let messages = Rc::new(RefCell::new(Vec::new()));
    cx.update(|_, cx| {
        let messages = messages.clone();
        cx.update_global::<MinibufferRouting, _>(|routing, _| {
            routing.set_message_hook(Some(Rc::new(move |_, _, text, _| {
                messages.borrow_mut().push(text.to_string());
                true
            })));
        });
    });
    World {
        workspace,
        cx,
        messages,
        fs: params.fs.clone(),
    }
}

impl World {
    fn run(&mut self, action: impl Action) {
        self.cx.dispatch_action(action);
        self.cx.run_until_parked();
    }

    fn keystrokes(&mut self, keystrokes: &str) {
        self.cx.simulate_keystrokes(keystrokes);
        self.cx.run_until_parked();
    }

    /// Types `text` into the open prompt and confirms it.
    fn answer(&mut self, text: &str) {
        self.cx.simulate_input(text);
        self.cx.run_until_parked();
        self.run(minibuffer::Confirm);
    }

    fn messages(&self) -> Vec<String> {
        self.messages.borrow().clone()
    }

    fn names(&mut self) -> Vec<String> {
        self.cx.read(|cx| {
            ScratchBuffers::global(cx)
                .expect("the registry is installed")
                .read(cx)
                .names()
                .map(str::to_string)
                .collect()
        })
    }

    fn titles(&mut self) -> Vec<String> {
        self.cx.read(|cx| {
            self.workspace
                .read(cx)
                .active_pane()
                .read(cx)
                .items()
                .map(|item| item.tab_content_text(0, cx).to_string())
                .collect()
        })
    }

    fn active_editor(&mut self) -> Entity<Editor> {
        self.cx
            .read(|cx| self.workspace.read(cx).active_item_as::<Editor>(cx))
            .expect("an editor is active")
    }

    fn buffer_of(&mut self, editor: &Entity<Editor>) -> Entity<Buffer> {
        self.cx.read(|cx| {
            editor
                .read(cx)
                .buffer()
                .read(cx)
                .as_singleton()
                .expect("a singleton")
        })
    }

    fn insert(&mut self, text: &str) {
        let editor = self.active_editor();
        self.cx
            .update(|window, cx| editor.update(cx, |editor, cx| editor.insert(text, window, cx)));
        self.cx.run_until_parked();
    }

    fn prompt_open(&mut self) -> bool {
        self.cx.read(|cx| {
            self.workspace
                .read(cx)
                .active_modal::<SessionView>(cx)
                .is_some()
        })
    }

    /// A scratch buffer `*scratch*` holding `text`, active and focused.
    fn scratch_with(&mut self, text: &str) -> Entity<Editor> {
        self.run(Scratch);
        if !text.is_empty() {
            self.insert(text);
        }
        let editor = self.active_editor();
        self.cx
            .update(|window, cx| window.focus(&editor.focus_handle(cx), cx));
        self.cx.run_until_parked();
        editor
    }

    /// The entry of the buffer `editor` shows.
    fn id_of(&mut self, editor: &Entity<Editor>) -> BufferId {
        let buffer = self.buffer_of(editor);
        self.cx
            .read(|cx| crate::kinds::registry_id_of(&buffer, cx))
            .expect("the buffer is in the live registry")
    }

    fn save_buffer(&mut self, id: BufferId) -> Task<Result<bool>> {
        let workspace = self.workspace.clone();
        self.cx
            .update(|window, cx| save_buffer(id, &workspace, window, cx))
    }

    async fn file(&self, path: &str) -> Option<String> {
        self.fs.load(Path::new(path)).await.ok()
    }

    /// Asserts that `editor` still shows a scratch buffer `*scratch*` holding `text`.
    fn assert_still_scratch(&mut self, editor: &Entity<Editor>, text: &str) {
        let buffer = self.buffer_of(editor);
        self.cx.read(|cx| {
            let buffer = buffer.read(cx);
            assert!(buffer.file().is_none());
            assert!(buffer.is_discardable());
            assert_eq!(buffer.text(), text);
            assert!(editor.read(cx).addon::<ScratchAddon>().is_some());
        });
        assert_eq!(self.names(), ["*scratch*"]);
        assert!(!self.prompt_open(), "every prompt closed");
    }
}

#[gpui::test]
async fn save_asks_for_a_path_and_writes_the_text_there(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.scratch_with("fun main() {}\n");

    world.keystrokes("ctrl-x ctrl-s");

    assert!(world.prompt_open(), "the minibuffer asks for the file");
    assert!(!world.cx.did_prompt_for_new_path(), "no file dialog");
    world.answer("Main.kt");

    assert_eq!(
        world.file("/root/Main.kt").await.as_deref(),
        Some("fun main() {}\n")
    );
    assert!(!world.prompt_open());
    assert!(world.messages().is_empty());
}

#[gpui::test]
async fn a_saved_scratch_shows_its_file_name_follows_its_language_and_frees_its_name(
    cx: &mut TestAppContext,
) {
    let mut world = setup(cx).await;
    let editor = world.scratch_with("val x = 1\n");
    let buffer = world.buffer_of(&editor);

    world.keystrokes("ctrl-x ctrl-s");
    world.answer("Main.kt");

    assert_eq!(world.titles(), ["Main.kt"]);
    assert!(world.names().is_empty(), "the name is released");
    world.cx.read(|cx| {
        let buffer = buffer.read(cx);
        assert!(buffer.file().is_some());
        assert!(!buffer.is_discardable());
        assert!(!buffer.is_fundamental());
        let language = buffer
            .language()
            .map(|language| language.name().to_string());
        assert_eq!(language.as_deref(), Some("Kotlin"));
        assert!(editor.read(cx).addon::<ScratchAddon>().is_none());
    });
}

#[gpui::test]
async fn cancelling_the_file_prompt_keeps_the_scratch_buffer(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let editor = world.scratch_with("draft");
    world.keystrokes("ctrl-x ctrl-s");
    assert!(world.prompt_open());

    world.run(minibuffer::Cancel);

    world.assert_still_scratch(&editor, "draft");
    assert_eq!(world.titles(), ["*scratch*"]);
    assert!(world.messages().is_empty());
}

#[gpui::test]
async fn answering_no_leaves_an_existing_file_and_the_scratch_buffer_alone(
    cx: &mut TestAppContext,
) {
    let mut world = setup(cx).await;
    let editor = world.scratch_with("draft");
    world.keystrokes("ctrl-x ctrl-s");
    world.answer("notes.txt");
    assert!(world.prompt_open(), "the overwrite question is asked");

    world.answer("no");

    assert_eq!(
        world.file("/root/notes.txt").await.as_deref(),
        Some("notes\n")
    );
    world.assert_still_scratch(&editor, "draft");
}

#[gpui::test]
async fn answering_yes_overwrites_an_existing_file(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let editor = world.scratch_with("draft\n");
    world.keystrokes("ctrl-x ctrl-s");
    world.answer("/root/notes.txt");

    world.answer("yes");

    assert_eq!(
        world.file("/root/notes.txt").await.as_deref(),
        Some("draft\n")
    );
    assert!(!world.prompt_open());
    assert!(world.names().is_empty());
    let buffer = world.buffer_of(&editor);
    assert!(world.cx.read(|cx| buffer.read(cx).file().is_some()));
}

#[gpui::test]
async fn a_missing_directory_saves_nothing_and_says_so(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let editor = world.scratch_with("draft");
    world.keystrokes("ctrl-x ctrl-s");

    world.answer("/root/missing/Main.kt");

    assert_eq!(
        world.messages(),
        [missing_directory_message(Path::new("/root/missing"))]
    );
    assert_eq!(
        missing_directory_message(Path::new("/root/missing")),
        "No such directory: /root/missing"
    );
    assert!(world.file("/root/missing/Main.kt").await.is_none());
    world.assert_still_scratch(&editor, "draft");
}

#[gpui::test]
async fn save_as_on_a_file_buffer_keeps_the_file_dialog(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let path = world
        .cx
        .read(|cx| {
            world
                .workspace
                .read(cx)
                .project()
                .read(cx)
                .find_project_path("/root/notes.txt", cx)
        })
        .expect("notes.txt is in the worktree");
    let open = world
        .workspace
        .update_in(&mut world.cx, |workspace, window, cx| {
            workspace.open_path(path, None, true, window, cx)
        });
    open.await.expect("the file opens");
    world.cx.run_until_parked();

    let answered = world
        .workspace
        .update_in(&mut world.cx, |workspace, window, cx| {
            let item = workspace.active_item(cx).expect("notes.txt is active");
            prompt_for_path(
                workspace,
                Some(item.as_ref()),
                Some("notes.txt".to_string()),
                window,
                cx,
            )
            .is_some()
        });
    assert!(!answered, "the scratch prompt does not answer for a file");
    assert!(!world.prompt_open());

    world.keystrokes("ctrl-x ctrl-w");

    assert!(world.cx.did_prompt_for_new_path(), "the file dialog asks");
    assert!(!world.prompt_open(), "the minibuffer does not");
    world.cx.simulate_new_path_selection(|_| None);
    world.cx.run_until_parked();
}

#[gpui::test]
async fn saving_an_untitled_file_in_another_pane_keeps_the_file_dialog(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let scratch = world.scratch_with("draft");
    let project = world
        .cx
        .read(|cx| world.workspace.read(cx).project().clone());
    let (scratch_pane, other_pane, untitled) =
        world
            .workspace
            .update_in(&mut world.cx, |workspace, window, cx| {
                let scratch_pane = workspace.active_pane().clone();
                let other_pane =
                    workspace.split_pane(scratch_pane.clone(), SplitDirection::Right, window, cx);
                let buffer = project.update(cx, |project, cx| {
                    project.create_local_buffer("", None, false, cx)
                });
                let untitled = cx.new(|cx| {
                    let mut editor = Editor::for_buffer(buffer, Some(project.clone()), window, cx);
                    editor.insert("unsaved", window, cx);
                    editor
                });
                other_pane.update(cx, |pane, cx| {
                    pane.add_item(Box::new(untitled.clone()), false, false, None, window, cx)
                });
                (scratch_pane, other_pane, untitled)
            });
    world
        .cx
        .update(|window, cx| window.focus(&scratch.focus_handle(cx), cx));
    world.cx.run_until_parked();
    world.cx.read(|cx| {
        assert_eq!(world.workspace.read(cx).active_pane(), &scratch_pane);
        assert!(untitled.read(cx).buffer().read(cx).is_dirty(cx));
    });

    // The way Save All saves an item of a pane that is not the active one.
    let item: Box<dyn ItemHandle> = Box::new(untitled.clone());
    let pane = other_pane.downgrade();
    let save = world.cx.update(|window, cx| {
        window.spawn(cx, async move |cx| {
            Pane::save_item(project, &pane, item.as_ref(), SaveIntent::Save, cx).await
        })
    });
    world.cx.run_until_parked();

    assert!(!world.prompt_open(), "the minibuffer does not ask");
    assert!(world.cx.did_prompt_for_new_path(), "the file dialog asks");
    world.cx.simulate_new_path_selection(|_| None);
    world.cx.run_until_parked();
    assert!(!save.await.expect("the save ends"), "nothing is saved");
    world.assert_still_scratch(&scratch, "draft");
}

#[gpui::test]
async fn saving_a_scratch_of_another_project_saves_nothing_and_says_so(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let foreign = world.cx.update(|window, cx| {
        let buffer = cx.new(|cx| {
            let mut buffer = Buffer::local("draft", cx);
            buffer.set_discardable(true, cx);
            buffer
        });
        cx.new(|cx| Editor::for_buffer(buffer, None, window, cx))
    });

    let answer = world
        .workspace
        .update_in(&mut world.cx, |workspace, window, cx| {
            let item: Box<dyn ItemHandle> = Box::new(foreign.clone());
            prompt_for_path(workspace, Some(item.as_ref()), None, window, cx)
        })
        .expect("the scratch prompt answers for a discardable buffer");
    world.cx.run_until_parked();

    assert_eq!(answer.await.ok().flatten(), None, "no path");
    assert_eq!(world.messages(), [OTHER_PROJECT_MESSAGE]);
    assert!(!world.prompt_open());
}

#[gpui::test]
async fn an_empty_scratch_saves_an_empty_file_and_its_name_can_be_reused(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.scratch_with("");
    world.keystrokes("ctrl-x ctrl-s");
    world.answer("empty.txt");
    assert_eq!(world.file("/root/empty.txt").await.as_deref(), Some(""));
    assert!(world.names().is_empty());

    world.run(Scratch);

    assert_eq!(world.names(), ["*scratch*"]);
    assert_eq!(world.titles(), ["empty.txt", "*scratch*"]);
    let editor = world.active_editor();
    world.assert_still_scratch(&editor, "");
}

#[gpui::test]
async fn a_failed_write_keeps_the_scratch_buffer_and_says_why(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let editor = world.scratch_with("draft");
    world.keystrokes("ctrl-x ctrl-s");

    // A directory cannot be written as a file.
    world.answer("/root/sub");

    let messages = world.messages();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(messages[0].starts_with("Failed to save"), "{messages:?}");
    assert!(!world.cx.has_pending_prompt(), "no dialog");
    world.assert_still_scratch(&editor, "draft");
    assert_eq!(world.titles(), ["*scratch*"]);
}

#[gpui::test]
async fn save_buffer_of_a_scratch_asks_for_the_name_and_writes_the_file(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let editor = world.scratch_with("fun main() {}\n");
    let id = world.id_of(&editor);

    let saving = world.save_buffer(id);
    world.cx.run_until_parked();
    assert!(world.prompt_open(), "the minibuffer asks for the file");
    world.answer("Main.kt");

    assert!(saving.await.expect("the save ends"));
    assert_eq!(
        world.file("/root/Main.kt").await.as_deref(),
        Some("fun main() {}\n")
    );
    assert!(!world.prompt_open());
    assert!(world.messages().is_empty());
}

#[gpui::test]
async fn the_first_save_of_a_scratch_without_a_project_asks_with_the_home_directory(
    cx: &mut TestAppContext,
) {
    let mut world = setup_with(cx, &[]).await;
    let editor = world.scratch_with("draft");
    let id = world.id_of(&editor);

    let saving = world.save_buffer(id);
    world.cx.run_until_parked();
    assert!(world.prompt_open());
    // The home directory is not in the test file system, so accepting the default names it.
    world.run(minibuffer::Confirm);

    assert!(!saving.await.expect("the save ends"));
    assert_eq!(
        world.messages(),
        [missing_directory_message(util::paths::home_dir())]
    );
    world.assert_still_scratch(&editor, "draft");
}

#[gpui::test]
async fn a_cancelled_save_of_a_scratch_is_not_saved_and_leaves_nothing_pending(
    cx: &mut TestAppContext,
) {
    let mut world = setup(cx).await;
    let editor = world.scratch_with("draft");
    let id = world.id_of(&editor);
    let saving = world.save_buffer(id);
    world.cx.run_until_parked();
    assert!(world.prompt_open());

    world.run(minibuffer::Cancel);

    assert!(!saving.await.expect("the save ends"));
    world.assert_still_scratch(&editor, "draft");
    assert!(world.messages().is_empty());
    // Nothing is pending: a new save asks again, and its answer is not the old cancel.
    let again = world.save_buffer(id);
    world.cx.run_until_parked();
    assert!(world.prompt_open(), "a new save asks again");
    world.answer("Again.txt");
    assert!(again.await.expect("the save ends"));
    assert_eq!(
        world.file("/root/Again.txt").await.as_deref(),
        Some("draft\n")
    );
}

#[gpui::test]
async fn a_failed_write_is_echoed_and_the_scratch_is_kept(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let editor = world.scratch_with("draft");
    let id = world.id_of(&editor);
    let saving = world.save_buffer(id);
    world.cx.run_until_parked();

    // A directory cannot be written as a file.
    world.answer("/root/sub");

    assert!(!saving.await.expect("the save ends"));
    let messages = world.messages();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(
        messages[0].starts_with("Could not save *scratch*:"),
        "{messages:?}"
    );
    world.assert_still_scratch(&editor, "draft");
}

#[gpui::test]
async fn a_second_save_of_the_same_buffer_waits_for_the_first_and_asks_nothing_more(
    cx: &mut TestAppContext,
) {
    let mut world = setup(cx).await;
    let editor = world.scratch_with("draft");
    let id = world.id_of(&editor);
    let first = world.save_buffer(id);
    world.cx.run_until_parked();
    assert!(world.prompt_open());

    let second = world.save_buffer(id);
    world.cx.run_until_parked();
    assert!(world.prompt_open(), "the first question is still open");

    world.answer("Once.txt");

    assert!(first.await.expect("the first save ends"));
    assert!(second.await.expect("the second save ends"));
    assert!(!world.prompt_open(), "no second question was asked");
    assert_eq!(
        world.file("/root/Once.txt").await.as_deref(),
        Some("draft\n")
    );
}

/// Installs a handler that answers the pane `None` first and writes the note later, as the real
/// save flow does: the scratch is killed after the answer when `written`, else the write fails.
fn install_note_handler(world: &mut World, written: bool) {
    world.cx.update(|_, cx| {
        set_scratch_save_handler(
            Rc::new(move |request, _, cx| {
                request.reply.send(None);
                let note = begin_note_write(&request.buffer, cx);
                let name = request.name;
                cx.spawn(async move |_, cx| {
                    cx.background_spawn(async {}).await;
                    cx.update(|cx| {
                        if written {
                            ScratchBuffers::kill(&name, cx);
                        }
                        note.finish(written);
                    });
                })
                .detach();
            }),
            cx,
        );
    });
}

#[gpui::test]
async fn a_scratch_that_goes_to_a_note_counts_as_saved(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    install_note_handler(&mut world, true);
    let editor = world.scratch_with("a thought");
    let id = world.id_of(&editor);

    let saving = world.save_buffer(id);
    world.cx.run_until_parked();

    assert!(!world.prompt_open(), "the handler asks nothing");
    assert!(saving.await.expect("the save ends"));
    assert!(world.names().is_empty());
    assert!(world.cx.read(|cx| live::row(id, cx)).is_none());
}

#[gpui::test]
async fn a_failed_note_write_is_not_saved_and_does_not_hang(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    install_note_handler(&mut world, false);
    let editor = world.scratch_with("a thought");
    let id = world.id_of(&editor);

    let saving = world.save_buffer(id);
    world.cx.run_until_parked();

    assert!(!saving.await.expect("the save ends"));
    world.assert_still_scratch(&editor, "a thought");
    // Nothing is left in flight: a new save is handled by the handler again.
    let again = world.save_buffer(id);
    world.cx.run_until_parked();
    assert!(!again.await.expect("the second save ends"));
}

#[gpui::test]
async fn save_buffer_of_a_file_saves_it_with_no_question(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let path = world
        .cx
        .read(|cx| {
            world
                .workspace
                .read(cx)
                .project()
                .read(cx)
                .find_project_path("/root/notes.txt", cx)
        })
        .expect("notes.txt is in the worktree");
    let open = world
        .workspace
        .update_in(&mut world.cx, |workspace, window, cx| {
            workspace.open_path(path, None, true, window, cx)
        });
    open.await.expect("the file opens");
    world.cx.run_until_parked();
    world.insert("more ");
    let editor = world.active_editor();
    let id = world.id_of(&editor);

    let saving = world.save_buffer(id);
    world.cx.run_until_parked();

    assert!(saving.await.expect("the save ends"));
    assert!(!world.prompt_open());
    assert!(!world.cx.did_prompt_for_new_path());
    assert!(!world.cx.has_pending_prompt());
    assert_eq!(
        world.file("/root/notes.txt").await.as_deref(),
        Some("more notes\n")
    );
    assert!(world.messages().is_empty());
}

#[gpui::test]
async fn save_buffer_of_a_buffer_that_is_gone_is_not_saved(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let saving = world.save_buffer(BufferId::new(999));
    world.cx.run_until_parked();
    assert!(!saving.await.expect("the save ends"));
    assert!(!world.prompt_open());
}
