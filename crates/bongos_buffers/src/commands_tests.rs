//! Tests of the scratch commands and of the scratch rows of the buffer switcher.

use std::{cell::RefCell, path::Path, rc::Rc, sync::Arc};

use bongos_emacs::actions::UniversalArgument;
use bongos_minibuffer::{ReadKeyView, SessionView};
use bongos_navigation::actions::{KillBuffer, SwitchBuffer};
use editor::Editor;
use gpui::{
    Action, AppContext as _, BorrowAppContext as _, Entity, Focusable as _, KeyBinding,
    SharedString, TestAppContext, VisualTestContext, WindowHandle,
};
use project::{Fs, Project};
use serde_json::json;
use settings::SettingsStore;
use workspace::{
    AppState, CloseActiveItem, ItemHandle, MinibufferRouting, MultiWorkspace, Pane, SaveIntent,
    SplitDirection, Workspace, WorkspaceHandle as _, item::test::TestItem,
};
use zed_actions::minibuffer;

use crate::actions::{
    FundamentalMode, KillScratch, NewScratch, OFF_MESSAGE, Scratch, ToggleReadOnly,
};
use crate::commands::{
    EDITABLE_MESSAGE, FUNDAMENTAL_MESSAGE, NOT_A_TEXT_BUFFER, READ_ONLY_MESSAGE, name_taken_message,
};
use crate::registry::ScratchBuffers;
use crate::switcher::ScratchSwitcher;
use bongos_navigation::switcher::extensions::SwitcherExtension as _;

struct World {
    workspace: Entity<Workspace>,
    cx: VisualTestContext,
    messages: Rc<RefCell<Vec<String>>>,
    fs: Arc<dyn Fs>,
}

/// A window on a project with `notes.txt` and `other.txt`, scratch buffers on, and the key `f2`
/// bound to `buffer: scratch`. Messages of the echo area are collected.
async fn setup(cx: &mut TestAppContext) -> World {
    let params = cx.update(|cx| {
        let params = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        bongos_emacs::init(cx);
        bongos_navigation::init(cx);
        crate::init(cx);
        cx.bind_keys([
            KeyBinding::new("ctrl-u", UniversalArgument, Some("Editor")),
            KeyBinding::new("f2", Scratch, None),
        ]);
        params
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.scratch_buffers.get_or_insert_default().enabled = Some(true);
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![
                    "scratch_buffer_name".to_string(),
                    "switch_buffer".to_string(),
                ]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
    });
    params
        .fs
        .as_fake()
        .insert_tree(
            "/root",
            json!({ "notes.txt": "notes\n", "other.txt": "other\n" }),
        )
        .await;
    let project = Project::test(params.fs.clone(), ["/root".as_ref()], cx).await;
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

    fn set_enabled(&mut self, enabled: bool) {
        self.cx.update(|_, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.scratch_buffers.get_or_insert_default().enabled = Some(enabled);
                });
            });
        });
        self.cx.run_until_parked();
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

    fn active_pane(&mut self) -> Entity<Pane> {
        self.cx
            .read(|cx| self.workspace.read(cx).active_pane().clone())
    }

    fn panes(&mut self) -> Vec<Entity<Pane>> {
        self.cx.read(|cx| self.workspace.read(cx).center_panes())
    }

    fn titles(&mut self, pane: &Entity<Pane>) -> Vec<String> {
        self.cx.read(|cx| {
            pane.read(cx)
                .items()
                .map(|item| item.tab_content_text(0, cx).to_string())
                .collect()
        })
    }

    fn active_editor(&mut self) -> Option<Entity<Editor>> {
        self.cx
            .read(|cx| self.workspace.read(cx).active_item_as::<Editor>(cx))
    }

    fn active_text(&mut self) -> String {
        let editor = self.active_editor().expect("an editor is active");
        self.cx.read(|cx| editor.read(cx).text(cx))
    }

    fn insert(&mut self, text: &str) {
        let editor = self.active_editor().expect("an editor is active");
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

    async fn open(&mut self, rel: &str) -> Entity<Editor> {
        let path = self
            .cx
            .read(|cx| self.workspace.file_project_paths(cx))
            .into_iter()
            .find(|path| path.path.as_unix_str() == rel)
            .unwrap_or_else(|| panic!("{rel} is in the worktree"));
        let task = self
            .workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                workspace.open_path(path, None, true, window, cx)
            });
        let item = task.await.expect("the file opens");
        self.cx.run_until_parked();
        self.cx
            .read(|cx| item.act_as::<Editor>(cx))
            .expect("a file opens as an editor")
    }

    fn focus(&mut self, editor: &Entity<Editor>) {
        self.cx
            .update(|window, cx| window.focus(&editor.focus_handle(cx), cx));
        self.cx.run_until_parked();
    }

    fn close_active_item(&mut self) {
        self.run(CloseActiveItem::default());
    }
}

#[gpui::test]
async fn scratch_twice_gives_one_buffer_with_its_text(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.run(Scratch);
    assert_eq!(world.names(), ["*scratch*"]);
    world.insert("draft");
    world.run(Scratch);
    assert_eq!(world.names(), ["*scratch*"]);
    let pane = world.active_pane();
    assert_eq!(world.titles(&pane), ["*scratch*"]);
    assert_eq!(world.active_text(), "draft");

    world.close_active_item();
    assert!(world.titles(&pane).is_empty());
    world.run(Scratch);
    assert_eq!(world.names(), ["*scratch*"]);
    assert_eq!(world.titles(&pane), ["*scratch*"]);
    assert_eq!(world.active_text(), "draft");
}

#[gpui::test]
async fn scratch_with_a_prefix_argument_splits_right_when_there_is_one_pane(
    cx: &mut TestAppContext,
) {
    let mut world = setup(cx).await;
    world.open("notes.txt").await;
    assert_eq!(world.panes().len(), 1);

    world.keystrokes("ctrl-u f2");

    let panes = world.panes();
    assert_eq!(panes.len(), 2);
    assert_eq!(world.titles(&panes[0]), ["notes.txt"]);
    assert_eq!(world.titles(&panes[1]), ["*scratch*"]);
    assert_eq!(world.names(), ["*scratch*"]);
}

#[gpui::test]
async fn scratch_with_a_prefix_argument_uses_the_next_pane_when_there_are_two(
    cx: &mut TestAppContext,
) {
    let mut world = setup(cx).await;
    let editor = world.open("notes.txt").await;
    let first = world.active_pane();
    world
        .workspace
        .update_in(&mut world.cx, |workspace, window, cx| {
            workspace.split_pane(first.clone(), SplitDirection::Right, window, cx);
        });
    world.focus(&editor);
    assert_eq!(world.panes().len(), 2);

    world.keystrokes("ctrl-u f2");

    let panes = world.panes();
    assert_eq!(panes.len(), 2, "no third pane");
    assert_eq!(world.titles(&panes[0]), ["notes.txt"]);
    assert_eq!(world.titles(&panes[1]), ["*scratch*"]);
}

#[gpui::test]
async fn scratch_without_a_prefix_argument_stays_in_the_active_pane(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.open("notes.txt").await;

    world.keystrokes("f2");

    let panes = world.panes();
    assert_eq!(panes.len(), 1);
    assert_eq!(world.titles(&panes[0]), ["notes.txt", "*scratch*"]);
}

#[gpui::test]
async fn new_scratch_takes_the_default_name_on_return(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.run(Scratch);
    world.run(NewScratch);
    assert!(world.prompt_open());

    world.run(minibuffer::Confirm);

    assert_eq!(world.names(), ["*scratch*", "*scratch-2*"]);
    assert!(!world.prompt_open());
    let pane = world.active_pane();
    assert_eq!(world.titles(&pane), ["*scratch*", "*scratch-2*"]);
}

#[gpui::test]
async fn new_scratch_uses_a_typed_name_exactly_as_typed(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.run(NewScratch);

    world.answer("*sql*");

    assert_eq!(world.names(), ["*sql*"]);
    let pane = world.active_pane();
    assert_eq!(world.titles(&pane), ["*sql*"]);
    assert!(world.messages().is_empty());
}

#[gpui::test]
async fn new_scratch_trims_the_name_and_keeps_its_asterisks_as_typed(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.run(NewScratch);

    world.answer("  plain  ");

    assert_eq!(world.names(), ["plain"]);
}

#[gpui::test]
async fn new_scratch_refuses_a_blank_name_and_keeps_asking(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.run(NewScratch);

    world.answer("   ");

    assert!(world.names().is_empty());
    assert!(world.prompt_open());
}

#[gpui::test]
async fn new_scratch_with_an_existing_scratch_name_reveals_it(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.run(NewScratch);
    world.answer("*sql*");
    world.insert("select 1");
    world.close_active_item();
    let pane = world.active_pane();
    assert!(world.titles(&pane).is_empty());

    world.run(NewScratch);
    world.answer("*sql*");

    assert_eq!(world.names(), ["*sql*"]);
    assert_eq!(world.titles(&pane), ["*sql*"]);
    assert_eq!(world.active_text(), "select 1");
}

#[gpui::test]
async fn new_scratch_refuses_the_title_of_an_open_file_buffer(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.open("notes.txt").await;
    world.run(NewScratch);

    world.answer("notes.txt");

    assert!(world.names().is_empty());
    assert_eq!(world.messages(), [name_taken_message("notes.txt")]);
    assert_eq!(
        name_taken_message("notes.txt"),
        "Name is taken by a file buffer: notes.txt"
    );
    let pane = world.active_pane();
    assert_eq!(world.titles(&pane), ["notes.txt"]);
}

#[gpui::test]
async fn new_scratch_allows_the_name_of_a_file_that_is_not_open(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.open("notes.txt").await;
    world.run(NewScratch);

    world.answer("other.txt");

    assert_eq!(world.names(), ["other.txt"]);
    assert!(world.messages().is_empty());
}

#[gpui::test]
async fn cancelling_new_scratch_does_nothing(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.open("notes.txt").await;
    world.run(NewScratch);
    assert!(world.prompt_open());

    world.run(minibuffer::Cancel);

    assert!(!world.prompt_open());
    assert!(world.names().is_empty());
    assert!(world.messages().is_empty());
    let pane = world.active_pane();
    assert_eq!(world.titles(&pane), ["notes.txt"]);
}

#[gpui::test]
async fn fundamental_mode_keeps_the_path_of_a_file_buffer_and_it_still_saves(
    cx: &mut TestAppContext,
) {
    let mut world = setup(cx).await;
    let editor = world.open("notes.txt").await;

    world.run(FundamentalMode);

    assert_eq!(world.messages(), [FUNDAMENTAL_MESSAGE]);
    assert_eq!(FUNDAMENTAL_MESSAGE, "Fundamental mode");
    let path = world.cx.read(|cx| {
        let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
        let file = buffer.read(cx).file()?;
        Some(file.path().as_unix_str().to_string())
    });
    assert_eq!(path.as_deref(), Some("notes.txt"));

    world.insert("more ");
    let save = world
        .workspace
        .update_in(&mut world.cx, |workspace, window, cx| {
            workspace.save_active_item(SaveIntent::Save, window, cx)
        });
    save.await.expect("the buffer saves");
    world.cx.run_until_parked();
    let saved = world
        .fs
        .load(Path::new("/root/notes.txt"))
        .await
        .expect("the file is on disk");
    assert_eq!(saved, "more notes\n");
}

#[gpui::test]
async fn fundamental_mode_and_read_only_say_when_the_item_is_not_a_text_buffer(
    cx: &mut TestAppContext,
) {
    let mut world = setup(cx).await;
    world
        .workspace
        .update_in(&mut world.cx, |workspace, window, cx| {
            let item = cx.new(TestItem::new);
            workspace.add_item_to_active_pane(Box::new(item), None, true, window, cx);
        });
    world.cx.run_until_parked();

    world.run(FundamentalMode);
    world.run(ToggleReadOnly);

    assert_eq!(world.messages(), [NOT_A_TEXT_BUFFER, NOT_A_TEXT_BUFFER]);
    assert_eq!(NOT_A_TEXT_BUFFER, "Not a text buffer");
}

#[gpui::test]
async fn toggle_read_only_flips_the_buffer_and_says_which_way(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.run(Scratch);
    world.insert("abc");
    let editor = world.active_editor().expect("the scratch is active");
    let read_only = |world: &mut World| world.cx.read(|cx| editor.read(cx).read_only(cx));
    assert!(!read_only(&mut world));

    world.run(ToggleReadOnly);

    assert!(read_only(&mut world));
    world.insert("def");
    assert_eq!(
        world.active_text(),
        "abc",
        "a read-only buffer takes no edit"
    );

    world.run(ToggleReadOnly);

    assert!(!read_only(&mut world));
    world.insert("def");
    assert_eq!(world.active_text(), "abcdef");
    assert_eq!(world.messages(), [READ_ONLY_MESSAGE, EDITABLE_MESSAGE]);
}

#[gpui::test]
async fn kill_scratch_kills_a_scratch_and_closes_any_other_item(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.open("notes.txt").await;
    world.run(Scratch);
    world.insert("draft");
    let pane = world.active_pane();
    assert_eq!(world.titles(&pane), ["notes.txt", "*scratch*"]);

    world.run(KillScratch);

    assert!(
        world.names().is_empty(),
        "the buffer is dropped, text and all"
    );
    assert_eq!(world.titles(&pane), ["notes.txt"]);

    world.run(KillScratch);

    assert!(
        world.titles(&pane).is_empty(),
        "a file buffer closes as usual"
    );
}

#[gpui::test]
async fn every_command_only_echoes_while_scratch_buffers_are_off(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.set_enabled(false);

    world.run(Scratch);
    world.run(NewScratch);
    world.run(FundamentalMode);
    world.run(KillScratch);
    world.run(ToggleReadOnly);

    assert_eq!(world.messages(), [OFF_MESSAGE; 5]);
    assert!(world.names().is_empty());
    assert!(!world.prompt_open());
    let pane = world.active_pane();
    assert!(world.titles(&pane).is_empty());
}

#[gpui::test]
async fn the_switcher_creates_a_scratch_buffer_for_a_name_that_matches_no_row(
    cx: &mut TestAppContext,
) {
    let mut world = setup(cx).await;
    world.open("notes.txt").await;
    world.run(SwitchBuffer);

    world.answer("my-notes-xyz");

    assert_eq!(world.names(), ["my-notes-xyz"]);
    let pane = world.active_pane();
    assert_eq!(world.titles(&pane), ["notes.txt", "my-notes-xyz"]);
    assert!(world.active_editor().is_some());
    assert!(world.active_text().is_empty());
    assert!(!world.prompt_open());
    assert!(world.messages().is_empty());
}

#[gpui::test]
async fn the_switcher_creates_nothing_for_a_blank_name(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.run(SwitchBuffer);

    world.answer("   ");

    assert!(world.names().is_empty());
    let pane = world.active_pane();
    assert!(world.titles(&pane).is_empty());
}

#[gpui::test]
async fn the_switcher_creates_nothing_for_a_new_name_while_scratch_buffers_are_off(
    cx: &mut TestAppContext,
) {
    let mut world = setup(cx).await;
    world.set_enabled(false);
    world.run(SwitchBuffer);

    world.answer("my-notes-xyz");

    assert_eq!(world.messages(), [OFF_MESSAGE]);
    assert!(world.names().is_empty());
    let pane = world.active_pane();
    assert!(world.titles(&pane).is_empty());
}

#[gpui::test]
async fn the_switcher_marks_a_scratch_buffer_with_scratch(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.open("notes.txt").await;
    world.run(Scratch);
    let pane = world.active_pane();
    let annotations = world.cx.read(|cx| {
        pane.read(cx)
            .items()
            .map(|item| ScratchSwitcher.annotate(item.as_ref(), cx))
            .collect::<Vec<_>>()
    });
    assert_eq!(annotations, [None, Some(SharedString::from("scratch"))]);

    world.set_enabled(false);
    let annotations = world.cx.read(|cx| {
        pane.read(cx)
            .items()
            .map(|item| ScratchSwitcher.annotate(item.as_ref(), cx))
            .collect::<Vec<_>>()
    });
    assert_eq!(annotations, [None, None]);
}

#[gpui::test]
async fn the_switcher_lists_a_hidden_scratch_buffer_and_confirming_it_reveals_it(
    cx: &mut TestAppContext,
) {
    let mut world = setup(cx).await;
    // Closing a tab drops an empty scratch buffer only while the buffer list is off.
    world.cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.buffers.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    world.open("notes.txt").await;
    world.run(NewScratch);
    world.answer("*sql*");
    world.insert("select 1");
    let rows = |world: &mut World| {
        world.cx.read(|cx| {
            ScratchSwitcher
                .hidden_rows(world.workspace.read(cx), cx)
                .into_iter()
                .map(|row| (row.label.to_string(), row.kind.to_string()))
                .collect::<Vec<_>>()
        })
    };
    assert!(rows(&mut world).is_empty(), "a shown buffer is not hidden");

    world.close_active_item();
    world.run(NewScratch);
    world.answer("*other*");
    world.close_active_item();
    let pane = world.active_pane();
    assert_eq!(world.titles(&pane), ["notes.txt"]);
    // An empty scratch buffer that was shown is dropped when its last tab closes.
    assert_eq!(world.names(), ["*sql*"]);
    assert_eq!(
        rows(&mut world),
        [("*sql*".to_string(), "scratch".to_string())]
    );

    world.run(SwitchBuffer);
    world.cx.simulate_input("sql");
    world.cx.run_until_parked();
    world.run(minibuffer::Confirm);

    assert_eq!(world.titles(&pane), ["notes.txt", "*sql*"]);
    assert_eq!(world.active_text(), "select 1");
    assert!(rows(&mut world).is_empty());
}

#[gpui::test]
async fn ctrl_k_in_the_switcher_kills_a_scratch_buffer_without_asking(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.open("notes.txt").await;
    world.run(Scratch);
    world.insert("unsaved words");
    let pane = world.active_pane();

    world.run(SwitchBuffer);
    world.cx.simulate_input("scratch");
    world.cx.run_until_parked();
    world.run(KillBuffer);

    assert!(world.names().is_empty());
    assert_eq!(world.titles(&pane), ["notes.txt"]);
    let asked = world.cx.read(|cx| {
        world
            .workspace
            .read(cx)
            .active_modal::<ReadKeyView>(cx)
            .is_some()
    });
    assert!(!asked, "a scratch buffer is killed without a question");
}

#[gpui::test]
async fn the_switcher_extension_does_nothing_while_scratch_buffers_are_off(
    cx: &mut TestAppContext,
) {
    let mut world = setup(cx).await;
    world.run(Scratch);
    world.insert("draft");
    world.close_active_item();
    world.run(Scratch);
    let editor = world.active_editor().expect("the scratch is active");
    let item: Box<dyn ItemHandle> = Box::new(editor);

    world.set_enabled(false);

    world.cx.update(|window, cx| {
        assert!(!ScratchSwitcher.kill(item.as_ref(), window, cx));
    });
    world.cx.read(|cx| {
        assert!(ScratchSwitcher.annotate(item.as_ref(), cx).is_none());
        assert!(
            ScratchSwitcher
                .hidden_rows(world.workspace.read(cx), cx)
                .is_empty()
        );
    });
    assert_eq!(world.names(), ["*scratch*"]);
}

#[gpui::test]
async fn the_file_lists_never_include_a_scratch_buffer(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.open("notes.txt").await;
    world.run(Scratch);
    world.insert("draft");
    world.open("other.txt").await;
    world.run(Scratch);

    let (paths, recent, scratch_paths) = world.cx.read(|cx| {
        let workspace = world.workspace.read(cx);
        let mut paths = world
            .workspace
            .file_project_paths(cx)
            .into_iter()
            .map(|path| path.path.as_unix_str().to_string())
            .collect::<Vec<_>>();
        paths.sort();
        let recent = workspace
            .recent_navigation_history(None, cx)
            .into_iter()
            .map(|(path, _)| path.path.as_unix_str().to_string())
            .collect::<Vec<_>>();
        let scratch_paths = workspace
            .active_pane()
            .read(cx)
            .items()
            .filter(|item| item.tab_content_text(0, cx) == "*scratch*")
            .map(|item| (item.project_path(cx), item.project_paths(cx)))
            .collect::<Vec<_>>();
        (paths, recent, scratch_paths)
    });
    assert_eq!(paths, ["notes.txt", "other.txt"]);
    assert!(
        recent.iter().all(|path| path.ends_with(".txt")),
        "only files: {recent:?}"
    );
    assert_eq!(scratch_paths.len(), 1);
    assert!(scratch_paths[0].0.is_none());
    assert!(scratch_paths[0].1.is_empty());
}
