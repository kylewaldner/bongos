//! Tests of the quit notice: which scratch buffers it names, the echo in the active window and
//! the single log line written when the app quits.

use std::sync::Arc;

use gpui::{
    BorrowAppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext, WindowHandle,
};
use project::Project;
use settings::SettingsStore;
use workspace::{AppState, MultiWorkspace, Workspace};

use super::{announce_quit, quit_notice, take_logged_notices};
use crate::registry::{Origin, ScratchBuffers};

fn init(cx: &mut TestAppContext) -> Arc<AppState> {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        crate::init(cx);
        app_state
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.scratch_buffers.get_or_insert_default().enabled = Some(true);
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![bongos_minibuffer::MESSAGES.to_string()]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
    });
    take_logged_notices();
    app_state
}

async fn open_window(
    app_state: &Arc<AppState>,
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, VisualTestContext) {
    let project = Project::test(app_state.fs.clone(), [], cx).await;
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
    (workspace, cx)
}

fn activate(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
}

/// Creates the scratch buffer `name` holding `chars` characters.
fn scratch(workspace: &Entity<Workspace>, name: &str, chars: usize, cx: &mut VisualTestContext) {
    let editor = workspace.update_in(cx, |workspace, window, cx| {
        ScratchBuffers::create(workspace, name, Origin::User, window, cx)
            .expect("a local project creates")
    });
    cx.update(|_, cx| {
        let buffer = editor
            .read(cx)
            .buffer()
            .read(cx)
            .as_singleton()
            .expect("a singleton");
        buffer.update(cx, |buffer, cx| buffer.set_text("é".repeat(chars), cx));
    });
    cx.run_until_parked();
}

/// Quits the app the way the platform does, with no quit command.
fn shutdown(cx: &mut VisualTestContext) {
    let app: &mut TestAppContext = cx;
    app.update(|cx| cx.shutdown());
}

/// Announces from the app, outside any window update, as the quit command does.
fn announce(cx: &mut VisualTestContext) {
    let app: &mut TestAppContext = cx;
    app.update(announce_quit);
    cx.run_until_parked();
}

fn echoed(cx: &mut VisualTestContext) -> Vec<String> {
    cx.update(|window, cx| {
        bongos_minibuffer::minibuffer_for_window(window.window_handle(), cx)
            .expect("the window has a strip")
            .read(cx)
            .messages()
            .into_iter()
            .map(|line| line.text.to_string())
            .collect()
    })
}

fn notice(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| quit_notice(cx))
}

#[gpui::test]
async fn nothing_echoes_under_the_threshold(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, mut cx) = open_window(&app_state, cx).await;
    activate(&mut cx);
    scratch(&workspace, "*scratch*", 200, &mut cx);
    scratch(&workspace, "*sql*", 10, &mut cx);

    assert_eq!(notice(&mut cx), None, "200 characters is not over 200");
    announce(&mut cx);
    assert!(echoed(&mut cx).is_empty());
    assert!(take_logged_notices().is_empty());
}

#[gpui::test]
async fn an_app_shutdown_logs_the_notice_once(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, mut cx) = open_window(&app_state, cx).await;
    activate(&mut cx);
    scratch(&workspace, "*scratch*", 300, &mut cx);
    scratch(&workspace, "*sql*", 10, &mut cx);

    shutdown(&mut cx);
    assert_eq!(
        take_logged_notices(),
        ["Scratch buffers with text will be discarded: *scratch*"]
    );
}

#[gpui::test]
async fn the_notice_names_buffers_in_creation_order_and_echoes_once_without_logging(
    cx: &mut TestAppContext,
) {
    let app_state = init(cx);
    let (first, mut first_cx) = open_window(&app_state, cx).await;
    let (second, mut second_cx) = open_window(&app_state, cx).await;
    scratch(&second, "*sql*", 201, &mut second_cx);
    scratch(&first, "*scratch*", 300, &mut first_cx);
    scratch(&first, "*notes*", 3, &mut first_cx);
    activate(&mut first_cx);
    let active = first_cx.update(|window, cx| (cx.active_window(), window.window_handle()));
    assert_eq!(active.0, Some(active.1), "the first window is active");

    let expected = "Scratch buffers with text will be discarded: *sql*, *scratch*";
    assert_eq!(notice(&mut first_cx).as_deref(), Some(expected));
    announce(&mut first_cx);
    assert_eq!(echoed(&mut first_cx), [expected]);
    assert!(
        echoed(&mut second_cx).is_empty(),
        "only the active window echoes"
    );
    assert!(take_logged_notices().is_empty(), "the echo is not logged");
}

#[gpui::test]
async fn without_an_active_window_the_notice_is_only_logged(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, mut cx) = open_window(&app_state, cx).await;
    activate(&mut cx);
    scratch(&workspace, "*scratch*", 300, &mut cx);
    cx.deactivate_window();

    announce(&mut cx);
    assert!(echoed(&mut cx).is_empty());
    assert!(take_logged_notices().is_empty());

    shutdown(&mut cx);
    assert_eq!(
        take_logged_notices(),
        ["Scratch buffers with text will be discarded: *scratch*"]
    );
}

#[gpui::test]
async fn no_scratch_buffers_and_scratch_buffers_off_give_no_notice(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, mut cx) = open_window(&app_state, cx).await;
    activate(&mut cx);
    assert_eq!(notice(&mut cx), None);

    scratch(&workspace, "*scratch*", 300, &mut cx);
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.scratch_buffers.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    assert_eq!(notice(&mut cx), None);
    announce(&mut cx);
    assert!(echoed(&mut cx).is_empty());

    shutdown(&mut cx);
    assert!(take_logged_notices().is_empty());
}

/// Quitting and closing windows with file buffers hidden from every pane.
mod hidden_buffers {
    use std::{path::PathBuf, sync::Arc};

    use bongos_buffers_core::live::{self, BufferRow};
    use editor::Editor;
    use gpui::{
        AppContext as _, BorrowAppContext as _, Entity, Task, TestAppContext, VisualTestContext,
        WindowHandle,
    };
    use project::Project;
    use serde_json::json;
    use settings::SettingsStore;
    use workspace::{
        AppState, CloseIntent, ItemHandle as _, MultiWorkspace, OpenOptions, SaveIntent, Workspace,
    };

    const A: &str = "fun a() {}\n";
    const B: &str = "fun b() {}\n";

    /// The app with `/root/a.kt` and `/root/b.kt`. Each test runs in a new app, so the workspace
    /// hooks start unset; they are cleared here anyway.
    async fn setup(cx: &mut TestAppContext) -> Arc<AppState> {
        let app_state = cx.update(|cx| {
            workspace::buffers::clear_hide_hook(cx);
            workspace::buffers::clear_hidden_dirty_hook(cx);
            let app_state = AppState::test(cx);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            command_palette_hooks::init(cx);
            editor::init(cx);
            bongos_buffers_core::init(cx);
            crate::init(cx);
            app_state
        });
        set_settings(cx);
        app_state
            .fs
            .as_fake()
            .insert_tree("/root", json!({ "a.kt": A, "b.kt": B }))
            .await;
        app_state
    }

    fn set_settings(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    // An emptied window would show `*scratch*`, which these tests do not look at.
                    content.scratch_buffers.get_or_insert_default().enabled = Some(false);
                });
            });
        });
    }

    struct Win {
        handle: WindowHandle<MultiWorkspace>,
        workspace: Entity<Workspace>,
        cx: VisualTestContext,
    }

    async fn open_window(app_state: &Arc<AppState>, cx: &mut TestAppContext) -> Win {
        let project = Project::test(app_state.fs.clone(), ["/root".as_ref()], cx).await;
        let handle = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = handle
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .expect("the window holds a workspace");
        let cx = VisualTestContext::from_window(handle.into(), cx);
        cx.run_until_parked();
        Win {
            handle,
            workspace,
            cx,
        }
    }

    impl Win {
        async fn open(&mut self, name: &str) -> Entity<Editor> {
            let path = PathBuf::from("/root").join(name);
            let task = self
                .workspace
                .update_in(&mut self.cx, |workspace, window, cx| {
                    workspace.open_abs_path(path, OpenOptions::default(), window, cx)
                });
            let item = task.await.expect("the file opens");
            self.cx.run_until_parked();
            item.downcast::<Editor>()
                .expect("a file opens in an editor")
        }

        /// Opens `name` and types at its start.
        async fn open_edited(&mut self, name: &str) -> Entity<Editor> {
            let editor = self.open(name).await;
            editor.update_in(&mut self.cx, |editor, window, cx| {
                editor.insert("// x\n", window, cx)
            });
            self.cx.run_until_parked();
            editor
        }

        /// Opens `name`, types at its start and drops it from the registry, so the buffer layer
        /// does not list it and closing its window asks about it.
        async fn open_unlisted_edited(&mut self, name: &str) -> Entity<Editor> {
            let editor = self.open_edited(name).await;
            self.cx.update(|_, cx| {
                let id = live::id_for_item(&editor, cx).expect("the file is listed");
                assert!(live::remove(id, cx));
            });
            self.cx.run_until_parked();
            assert!(
                self.rows().iter().all(|row| row.name.as_ref() != name),
                "{name} is not listed"
            );
            editor
        }

        /// Closes the tab of `editor`, asking as a tab close does.
        fn close_tab(&mut self, editor: &Entity<Editor>) -> Task<anyhow::Result<()>> {
            let pane = self
                .workspace
                .read_with(&self.cx, |workspace, _| workspace.active_pane().clone());
            let task = pane.update_in(&mut self.cx, |pane, window, cx| {
                pane.close_item_by_id(editor.item_id(), SaveIntent::Close, window, cx)
            });
            self.cx.run_until_parked();
            task
        }

        async fn hide(&mut self, editor: &Entity<Editor>) {
            self.close_tab(editor).await.expect("the tab closes");
            self.cx.run_until_parked();
            assert!(!self.cx.has_pending_prompt(), "hiding asks nothing");
        }

        fn close(&mut self, intent: CloseIntent) -> Task<anyhow::Result<bool>> {
            let task = self
                .workspace
                .update_in(&mut self.cx, |workspace, window, cx| {
                    workspace.prepare_to_close(intent, window, cx)
                });
            self.cx.run_until_parked();
            task
        }

        /// Starts closing the whole window as the close-window action does, without running it.
        fn start_close_window(&mut self) {
            self.handle
                .update(&mut self.cx, |multi_workspace, window, cx| {
                    multi_workspace.close_window_unguarded(window, cx)
                })
                .expect("the window is open");
        }

        /// Closes the whole window as the close-window action does, up to its first prompt.
        fn close_window(&mut self) {
            self.start_close_window();
            self.cx.run_until_parked();
        }

        fn prompt(&mut self) -> Option<String> {
            self.cx.pending_prompt().map(|(message, _)| message)
        }

        fn rows(&mut self) -> Vec<BufferRow> {
            self.cx.update(|_, cx| live::list(cx))
        }
    }

    fn is_dirty(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> bool {
        editor.read_with(cx, |editor, cx| editor.buffer().read(cx).is_dirty(cx))
    }

    async fn on_disk(app_state: &Arc<AppState>, name: &str) -> String {
        app_state
            .fs
            .load(&PathBuf::from("/root").join(name))
            .await
            .expect("the file exists")
    }

    const HIDDEN_A: &str = "a.kt is hidden and contains unsaved edits. Do you want to save it?";

    #[gpui::test]
    async fn a_hidden_modified_file_is_asked_about_at_quit_and_saved(cx: &mut TestAppContext) {
        let app_state = setup(cx).await;
        let mut win = open_window(&app_state, cx).await;
        let editor = win.open_edited("a.kt").await;
        win.hide(&editor).await;
        assert!(win.rows()[0].shown_in.is_empty());

        let quit = win.close(CloseIntent::Quit);
        assert_eq!(win.prompt().as_deref(), Some(HIDDEN_A));
        win.cx.simulate_prompt_answer("Save");
        assert!(
            quit.await.expect("the quit runs"),
            "saving lets the quit go on"
        );
        win.cx.run_until_parked();
        assert!(!win.cx.has_pending_prompt(), "asked once");
        assert_eq!(on_disk(&app_state, "a.kt").await, format!("// x\n{A}"));
        assert!(!is_dirty(&editor, &mut win.cx));
    }

    #[gpui::test]
    async fn discarding_a_hidden_modified_file_quits(cx: &mut TestAppContext) {
        let app_state = setup(cx).await;
        let mut win = open_window(&app_state, cx).await;
        let editor = win.open_edited("a.kt").await;
        win.hide(&editor).await;

        let quit = win.close(CloseIntent::Quit);
        assert_eq!(win.prompt().as_deref(), Some(HIDDEN_A));
        win.cx.simulate_prompt_answer("Don't Save");
        assert!(quit.await.expect("the quit runs"));
        win.cx.run_until_parked();
        assert!(!win.cx.has_pending_prompt());
        assert_eq!(on_disk(&app_state, "a.kt").await, A);
        assert!(
            is_dirty(&editor, &mut win.cx),
            "the exit drops the edits, not the answer"
        );

        // The same quit does not ask about it again.
        let quit = win.close(CloseIntent::Quit);
        assert!(!win.cx.has_pending_prompt(), "asked once per quit");
        assert!(quit.await.expect("the quit runs"));
    }

    #[gpui::test]
    async fn discarding_a_hidden_buffer_then_cancelling_the_quit_keeps_its_edits(
        cx: &mut TestAppContext,
    ) {
        let app_state = setup(cx).await;
        let mut first = open_window(&app_state, cx).await;
        let mut second = open_window(&app_state, cx).await;
        let hidden = first.open_edited("a.kt").await;
        first.hide(&hidden).await;
        second.open_unlisted_edited("b.kt").await;

        // The quit asks each workspace in turn: the first discards a.kt, the second cancels.
        let quit = first.close(CloseIntent::Quit);
        assert_eq!(first.prompt().as_deref(), Some(HIDDEN_A));
        first.cx.simulate_prompt_answer("Don't Save");
        assert!(quit.await.expect("the quit runs"));
        let quit = second.close(CloseIntent::Quit);
        assert_eq!(
            second.prompt().as_deref(),
            Some("b.kt contains unsaved edits. Do you want to save it?"),
            "a.kt is not asked about twice"
        );
        second.cx.simulate_prompt_answer("Cancel");
        assert!(!quit.await.expect("the quit runs"), "cancel stops the quit");
        first.cx.run_until_parked();

        assert!(is_dirty(&hidden, &mut first.cx), "a.kt keeps its edits");
        assert_eq!(on_disk(&app_state, "a.kt").await, A);
        let row = first
            .rows()
            .into_iter()
            .find(|row| row.name.as_ref() == "a.kt");
        assert!(row.expect("a.kt stays listed").dirty);

        // The next quit asks about it again.
        let quit = first.close(CloseIntent::Quit);
        assert_eq!(first.prompt().as_deref(), Some(HIDDEN_A));
        first.cx.simulate_prompt_answer("Cancel");
        assert!(!quit.await.expect("the quit runs"));
        assert!(is_dirty(&hidden, &mut first.cx));
    }

    #[gpui::test]
    async fn a_hidden_buffer_discarded_by_a_window_close_keeps_its_edits_for_the_quit(
        cx: &mut TestAppContext,
    ) {
        let app_state = setup(cx).await;
        let mut win = open_window(&app_state, cx).await;
        let editor = win.open_edited("a.kt").await;
        win.hide(&editor).await;

        let close = win.close(CloseIntent::CloseWindow);
        assert_eq!(win.prompt().as_deref(), Some(HIDDEN_A));
        win.cx.simulate_prompt_answer("Don't Save");
        assert!(close.await.expect("the close runs"));
        win.cx.run_until_parked();
        assert!(
            is_dirty(&editor, &mut win.cx),
            "a window close reloads nothing"
        );
        assert_eq!(on_disk(&app_state, "a.kt").await, A);

        // The window close's answer is not the quit's: the quit asks again.
        let quit = win.close(CloseIntent::Quit);
        assert_eq!(win.prompt().as_deref(), Some(HIDDEN_A));
        win.cx.simulate_prompt_answer("Cancel");
        assert!(!quit.await.expect("the quit runs"));
        assert!(is_dirty(&editor, &mut win.cx));
    }

    #[gpui::test]
    async fn closing_a_window_during_a_quit_that_is_then_cancelled_keeps_a_discarded_buffer(
        cx: &mut TestAppContext,
    ) {
        let app_state = setup(cx).await;
        let mut first = open_window(&app_state, cx).await;
        let mut second = open_window(&app_state, cx).await;
        let mut third = open_window(&app_state, cx).await;
        let hidden = first.open_edited("a.kt").await;
        first.hide(&hidden).await;
        second.open_unlisted_edited("b.kt").await;

        // The quit asks the first window, which discards a.kt.
        let quit = first.close(CloseIntent::Quit);
        assert_eq!(first.prompt().as_deref(), Some(HIDDEN_A));
        first.cx.simulate_prompt_answer("Don't Save");
        assert!(quit.await.expect("the quit runs"));

        // Meanwhile the third window closes. With the quit under way no window stays open to
        // keep a.kt, so the close asks about it; discarding it there reloads nothing.
        third.close_window();
        assert_eq!(third.prompt().as_deref(), Some(HIDDEN_A));
        third.cx.simulate_prompt_answer("Don't Save");
        first.cx.run_until_parked();
        assert!(
            third.handle.read_with(&first.cx, |_, _| ()).is_err(),
            "the third window goes"
        );
        assert!(is_dirty(&hidden, &mut first.cx));

        // The quit is cancelled in the second window: a.kt keeps its edits.
        let quit = second.close(CloseIntent::Quit);
        assert_eq!(
            second.prompt().as_deref(),
            Some("b.kt contains unsaved edits. Do you want to save it?")
        );
        second.cx.simulate_prompt_answer("Cancel");
        assert!(!quit.await.expect("the quit runs"));
        first.cx.run_until_parked();
        assert!(is_dirty(&hidden, &mut first.cx), "a.kt keeps its edits");
        assert_eq!(on_disk(&app_state, "a.kt").await, A);

        // The next quit asks about it again.
        let quit = first.close(CloseIntent::Quit);
        assert_eq!(first.prompt().as_deref(), Some(HIDDEN_A));
        first.cx.simulate_prompt_answer("Cancel");
        assert!(!quit.await.expect("the quit runs"));
    }

    const B_PROMPT: &str = "b.kt contains unsaved edits. Do you want to save it?";

    #[gpui::test]
    async fn a_cancelled_second_quit_keeps_the_answers_of_the_quit_still_asking(
        cx: &mut TestAppContext,
    ) {
        let app_state = setup(cx).await;
        let mut first = open_window(&app_state, cx).await;
        let mut second = open_window(&app_state, cx).await;
        let hidden = first.open_edited("a.kt").await;
        first.hide(&hidden).await;
        second.open_unlisted_edited("b.kt").await;

        // The first quit discards a.kt in the first window, then waits on b.kt in the second.
        let quit = first.close(CloseIntent::Quit);
        assert_eq!(first.prompt().as_deref(), Some(HIDDEN_A));
        first.cx.simulate_prompt_answer("Don't Save");
        assert!(quit.await.expect("the quit runs"));
        let asking = second.close(CloseIntent::Quit);
        assert_eq!(second.prompt().as_deref(), Some(B_PROMPT));

        // A second quit starts meanwhile. The first window asks nothing, and the second
        // window's close, whose item is already being asked about, is cancelled.
        let quit = first.close(CloseIntent::Quit);
        assert!(quit.await.expect("the quit runs"));
        let cancelled = second.close(CloseIntent::Quit);
        assert!(!cancelled.await.expect("the quit runs"));

        second.cx.simulate_prompt_answer("Don't Save");
        assert!(asking.await.expect("the quit runs"));
        first.cx.run_until_parked();

        // The quit still asking kept its answer about a.kt.
        let quit = first.close(CloseIntent::Quit);
        assert!(
            !first.cx.has_pending_prompt(),
            "a.kt was answered for this quit"
        );
        assert!(quit.await.expect("the quit runs"));
        assert!(is_dirty(&hidden, &mut first.cx));
    }

    #[gpui::test]
    async fn the_second_pass_of_a_window_close_asks_only_about_the_kept_buffers(
        cx: &mut TestAppContext,
    ) {
        let app_state = setup(cx).await;
        let mut first = open_window(&app_state, cx).await;
        let mut second = open_window(&app_state, cx).await;
        let kept = first.open_edited("a.kt").await;
        // An unlisted untitled buffer, which a Don't Save leaves dirty.
        let untitled = first
            .workspace
            .update_in(&mut first.cx, |workspace, window, cx| {
                let project = workspace.project().clone();
                let buffer = project.update(cx, |project, cx| {
                    project.create_local_buffer("", None, false, cx)
                });
                let untitled = cx.new(|cx| {
                    let mut editor = Editor::for_buffer(buffer, Some(project), window, cx);
                    editor.insert("unsaved", window, cx);
                    editor
                });
                workspace.add_item_to_active_pane(
                    Box::new(untitled.clone()),
                    None,
                    true,
                    window,
                    cx,
                );
                untitled
            });
        first.cx.run_until_parked();
        first.cx.update(|_, cx| {
            if let Some(id) = live::id_for_item(&untitled, cx) {
                assert!(live::remove(id, cx));
            }
        });
        // A second workspace in the first window, with an unsaved file.
        let project = Project::test(app_state.fs.clone(), ["/root".as_ref()], cx).await;
        let other = first
            .handle
            .update(&mut first.cx, |multi_workspace, window, cx| {
                multi_workspace.test_add_workspace(project, window, cx)
            })
            .expect("the window is open");
        first.cx.run_until_parked();
        let original = std::mem::replace(&mut first.workspace, other);
        first.open_unlisted_edited("b.kt").await;
        first.workspace = original;

        // The first workspace keeps a.kt for the second window and asks about the untitled
        // buffer; the second workspace then asks about b.kt.
        first.close_window();
        assert_eq!(
            first.prompt().as_deref(),
            Some("This buffer contains unsaved edits. Do you want to save it?")
        );
        first.cx.simulate_prompt_answer("Don't Save");
        first.cx.run_until_parked();
        assert_eq!(first.prompt().as_deref(), Some(B_PROMPT));

        // Meanwhile the second window closes and goes.
        let second_close = second.close(CloseIntent::CloseWindow);
        assert!(second_close.await.expect("the close runs"));
        second.cx.update(|window, _| window.remove_window());
        first.cx.run_until_parked();
        first.cx.simulate_prompt_answer("Don't Save");
        first.cx.run_until_parked();

        // No window is left to keep a.kt: the close asks about it, and only about it.
        assert_eq!(
            first.prompt().as_deref(),
            Some("a.kt contains unsaved edits. Do you want to save it?")
        );
        first.cx.simulate_prompt_answer("Save");
        first.cx.run_until_parked();
        assert!(
            !first.cx.has_pending_prompt(),
            "the untitled buffer is not asked about again"
        );
        assert_eq!(on_disk(&app_state, "a.kt").await, format!("// x\n{A}"));
        assert!(!is_dirty(&kept, &mut first.cx));
        assert!(first.handle.read_with(&first.cx, |_, _| ()).is_err());
    }

    #[gpui::test]
    async fn closing_two_windows_at_once_asks_about_a_buffer_shown_only_in_one(
        cx: &mut TestAppContext,
    ) {
        let app_state = setup(cx).await;
        let mut first = open_window(&app_state, cx).await;
        let mut second = open_window(&app_state, cx).await;
        let shown = first.open_edited("a.kt").await;

        // Both windows close together: each may count on the other only until it closes too.
        first.start_close_window();
        second.start_close_window();
        first.cx.run_until_parked();
        assert_eq!(
            first.prompt().as_deref(),
            Some("a.kt contains unsaved edits. Do you want to save it?")
        );
        first.cx.simulate_prompt_answer("Save");
        first.cx.run_until_parked();
        assert!(!first.cx.has_pending_prompt(), "asked once");
        assert_eq!(on_disk(&app_state, "a.kt").await, format!("// x\n{A}"));
        assert!(!is_dirty(&shown, &mut first.cx));
        assert!(first.handle.read_with(&first.cx, |_, _| ()).is_err());
        assert!(second.handle.read_with(&first.cx, |_, _| ()).is_err());
    }

    #[gpui::test]
    async fn a_window_close_cancelled_in_a_later_workspace_leaves_none_closing(
        cx: &mut TestAppContext,
    ) {
        let app_state = setup(cx).await;
        let mut first = open_window(&app_state, cx).await;
        let second = open_window(&app_state, cx).await;
        // A second workspace in the first window, with an unsaved file.
        let project = Project::test(app_state.fs.clone(), ["/root".as_ref()], cx).await;
        let other = first
            .handle
            .update(&mut first.cx, |multi_workspace, window, cx| {
                multi_workspace.test_add_workspace(project, window, cx)
            })
            .expect("the window is open");
        first.cx.run_until_parked();
        let workspaces = first
            .handle
            .read_with(&first.cx, |multi_workspace, _| {
                multi_workspace.workspaces().count()
            })
            .expect("the window is open");
        assert_eq!(workspaces, 2);
        first.workspace = other;
        first.open_unlisted_edited("b.kt").await;

        first.close_window();
        assert_eq!(
            first.prompt().as_deref(),
            Some("b.kt contains unsaved edits. Do you want to save it?")
        );
        first.cx.simulate_prompt_answer("Cancel");
        first.cx.run_until_parked();
        assert!(first.handle.read_with(&first.cx, |_, _| ()).is_ok());
        let handle = first.handle;
        assert!(
            !first
                .cx
                .update(|_, cx| workspace::window_is_closing(handle.into(), cx)),
            "no workspace of the window is left closing"
        );
        assert!(second.handle.read_with(&first.cx, |_, _| ()).is_ok());
    }

    #[gpui::test]
    async fn a_hidden_buffer_that_fails_to_save_cancels_the_quit_and_says_why(
        cx: &mut TestAppContext,
    ) {
        let app_state = setup(cx).await;
        let mut win = open_window(&app_state, cx).await;
        let editor = win.open_edited("a.kt").await;
        win.hide(&editor).await;
        // The file changes on disk under the unsaved edits.
        let theirs = "fun theirs() {}\n";
        app_state
            .fs
            .as_fake()
            .insert_file("/root/a.kt", theirs.as_bytes().to_vec())
            .await;
        win.cx.run_until_parked();
        assert!(editor.read_with(&win.cx, |editor, cx| {
            editor
                .buffer()
                .read(cx)
                .as_singleton()
                .expect("a singleton")
                .read(cx)
                .has_conflict()
        }));

        let quit = win.close(CloseIntent::Quit);
        assert_eq!(win.prompt().as_deref(), Some(HIDDEN_A));
        win.cx.simulate_prompt_answer("Save");
        assert!(
            !quit.await.expect("the quit runs"),
            "a failed save cancels the quit"
        );
        win.cx.run_until_parked();
        assert!(!win.cx.has_pending_prompt());
        assert!(is_dirty(&editor, &mut win.cx), "the edits stay");
        assert_eq!(on_disk(&app_state, "a.kt").await, theirs);
        assert_eq!(
            win.workspace
                .read_with(&win.cx, |workspace, _| workspace.notification_ids().len()),
            1,
            "the failure is shown"
        );
        assert!(win.handle.read_with(&win.cx, |_, _| ()).is_ok());
    }

    #[gpui::test]
    async fn closing_a_window_while_the_other_waits_on_its_close_asks_about_hidden_buffers(
        cx: &mut TestAppContext,
    ) {
        let app_state = setup(cx).await;
        let mut first = open_window(&app_state, cx).await;
        let mut second = open_window(&app_state, cx).await;
        let hidden = first.open_edited("a.kt").await;
        first.hide(&hidden).await;
        second.open_unlisted_edited("b.kt").await;

        // The second window's close waits on its prompt.
        let second_close = second.close(CloseIntent::CloseWindow);
        assert_eq!(
            second.prompt().as_deref(),
            Some("b.kt contains unsaved edits. Do you want to save it?")
        );

        // The first window's close cannot count on the closing one to keep a.kt: its prompt
        // waits behind the second window's (the test platform answers prompts in order). The
        // second close is cancelled here, so that window does not ask about a.kt as well.
        let first_close = first.close(CloseIntent::CloseWindow);
        second.cx.simulate_prompt_answer("Cancel");
        assert!(!second_close.await.expect("the close runs"));
        first.cx.run_until_parked();

        assert_eq!(first.prompt().as_deref(), Some(HIDDEN_A));
        first.cx.simulate_prompt_answer("Save");
        assert!(first_close.await.expect("the close runs"));
        first.cx.run_until_parked();
        assert!(!first.cx.has_pending_prompt());
        assert_eq!(on_disk(&app_state, "a.kt").await, format!("// x\n{A}"));
        assert!(!is_dirty(&hidden, &mut first.cx));
    }

    #[gpui::test]
    async fn a_window_keeping_its_buffers_asks_when_the_other_window_closed_meanwhile(
        cx: &mut TestAppContext,
    ) {
        let app_state = setup(cx).await;
        let mut first = open_window(&app_state, cx).await;
        let mut second = open_window(&app_state, cx).await;
        let shown = first.open_edited("a.kt").await;
        first.open_unlisted_edited("b.kt").await;

        // The first window keeps a.kt for the second and asks only about b.kt.
        let first_close = first.close(CloseIntent::CloseWindow);
        assert_eq!(
            first.prompt().as_deref(),
            Some("b.kt contains unsaved edits. Do you want to save it?")
        );

        // Meanwhile the second window closes, asking nothing: the one prompt is still b.kt's.
        let second_close = second.close(CloseIntent::CloseWindow);
        assert_eq!(
            second.prompt().as_deref(),
            Some("b.kt contains unsaved edits. Do you want to save it?")
        );
        assert!(second_close.await.expect("the close runs"));
        second.cx.update(|window, _| window.remove_window());
        first.cx.run_until_parked();

        // No window is left to keep a.kt: the first window asks about it after all.
        first.cx.simulate_prompt_answer("Don't Save");
        first.cx.run_until_parked();
        assert_eq!(
            first.prompt().as_deref(),
            Some("a.kt contains unsaved edits. Do you want to save it?")
        );
        first.cx.simulate_prompt_answer("Save");
        assert!(first_close.await.expect("the close runs"));
        assert_eq!(on_disk(&app_state, "a.kt").await, format!("// x\n{A}"));
        assert!(!is_dirty(&shown, &mut first.cx));
    }

    #[gpui::test]
    async fn cancelling_keeps_the_app_and_the_hidden_buffer(cx: &mut TestAppContext) {
        let app_state = setup(cx).await;
        let mut win = open_window(&app_state, cx).await;
        let editor = win.open_edited("a.kt").await;
        win.hide(&editor).await;

        let quit = win.close(CloseIntent::Quit);
        assert_eq!(win.prompt().as_deref(), Some(HIDDEN_A));
        win.cx.simulate_prompt_answer("Cancel");
        assert!(!quit.await.expect("the quit runs"), "cancel stops the quit");
        assert!(win.handle.read_with(&win.cx, |_, _| ()).is_ok());
        assert!(is_dirty(&editor, &mut win.cx));
        let rows = win.rows();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].dirty);
        assert!(rows[0].shown_in.is_empty());
        assert_eq!(on_disk(&app_state, "a.kt").await, A);

        // A second quit asks again.
        let quit = win.close(CloseIntent::Quit);
        assert_eq!(win.prompt().as_deref(), Some(HIDDEN_A));
        win.cx.simulate_prompt_answer("Cancel");
        assert!(!quit.await.expect("the quit runs"));
    }

    #[gpui::test]
    async fn a_buffer_shown_in_one_window_and_hidden_in_another_is_asked_once(
        cx: &mut TestAppContext,
    ) {
        let app_state = setup(cx).await;
        let mut first = open_window(&app_state, cx).await;
        let mut second = open_window(&app_state, cx).await;
        let editor = first.open_edited("a.kt").await;
        let id = first.rows()[0].id;

        // A second view in the other window, hidden there.
        let workspace = second.workspace.clone();
        let pane = workspace.read_with(&second.cx, |workspace, _| workspace.active_pane().clone());
        second
            .cx
            .update(|window, cx| live::show(id, &workspace, &pane, window, cx));
        second.cx.run_until_parked();
        let view = pane
            .read_with(&second.cx, |pane, _| pane.active_item())
            .expect("the second window shows the buffer");
        assert_ne!(view.item_id(), editor.item_id());
        let hidden = second.workspace.update_in(&mut second.cx, |_, window, cx| {
            pane.update(cx, |pane, cx| {
                pane.close_item_by_id(view.item_id(), SaveIntent::Close, window, cx)
            })
        });
        second.cx.run_until_parked();
        assert!(!second.cx.has_pending_prompt(), "hiding asks nothing");
        hidden.await.expect("the tab closes");
        assert_eq!(first.rows()[0].shown_in.len(), 1);

        // The quit asks the hidden window nothing and the showing window once.
        let quit = second.close(CloseIntent::Quit);
        assert!(!second.cx.has_pending_prompt(), "it is shown elsewhere");
        assert!(quit.await.expect("the quit runs"));
        let quit = first.close(CloseIntent::Quit);
        assert_eq!(
            first.prompt().as_deref(),
            Some("a.kt contains unsaved edits. Do you want to save it?")
        );
        first.cx.simulate_prompt_answer("Save");
        assert!(quit.await.expect("the quit runs"));
        first.cx.run_until_parked();
        assert!(!first.cx.has_pending_prompt(), "asked once");
        assert_eq!(on_disk(&app_state, "a.kt").await, format!("// x\n{A}"));
    }

    #[gpui::test]
    async fn closing_one_of_two_windows_keeps_its_unsaved_buffers(cx: &mut TestAppContext) {
        let app_state = setup(cx).await;
        let mut first = open_window(&app_state, cx).await;
        let mut second = open_window(&app_state, cx).await;
        let hidden = first.open_edited("a.kt").await;
        first.hide(&hidden).await;
        first.open_edited("b.kt").await;
        drop(hidden);

        let close = first.close(CloseIntent::CloseWindow);
        assert!(
            !first.cx.has_pending_prompt(),
            "closing a window keeps them"
        );
        assert!(close.await.expect("the close runs"));
        first.cx.update(|window, _| window.remove_window());
        second.cx.run_until_parked();

        let mut rows = second.rows();
        rows.sort_by(|a, b| a.name.cmp(&b.name));
        let names: Vec<&str> = rows.iter().map(|row| row.name.as_ref()).collect();
        assert_eq!(names, ["a.kt", "b.kt"]);
        assert!(rows.iter().all(|row| row.dirty && row.shown_in.is_empty()));

        // Quitting from the window left asks about both, once.
        let quit = second.close(CloseIntent::Quit);
        let (message, detail) = second.cx.pending_prompt().expect("the quit asks");
        assert_eq!(
            message,
            "Do you want to save all changes in the following files?"
        );
        assert_eq!(detail, "a.kt\nb.kt");
        second.cx.simulate_prompt_answer("Save all");
        assert!(quit.await.expect("the quit runs"));
        second.cx.run_until_parked();
        assert!(!second.cx.has_pending_prompt());
        assert_eq!(on_disk(&app_state, "a.kt").await, format!("// x\n{A}"));
        assert_eq!(on_disk(&app_state, "b.kt").await, format!("// x\n{B}"));
    }

    /// A pane the tab of a dirty file closes in never asks, and the buffer stays with its edits:
    /// a fresh profile (no setting touched) closes tabs by hiding.
    #[gpui::test]
    async fn closing_the_tab_of_a_dirty_file_never_prompts_and_the_buffer_stays(
        cx: &mut TestAppContext,
    ) {
        let app_state = setup(cx).await;
        let mut win = open_window(&app_state, cx).await;
        let editor = win.open_edited("a.kt").await;

        let closing = win.close_tab(&editor);
        assert!(
            !win.cx.has_pending_prompt(),
            "closing a dirty tab asks nothing"
        );
        closing.await.expect("the tab closes");
        win.cx.run_until_parked();

        assert!(!win.cx.has_pending_prompt());
        let pane_items = win.workspace.read_with(&win.cx, |workspace, cx| {
            workspace.active_pane().read(cx).items_len()
        });
        assert_eq!(pane_items, 0, "the tab is gone");
        let rows = win.rows();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].dirty && rows[0].shown_in.is_empty());
        assert!(is_dirty(&editor, &mut win.cx), "the edits stay");
        assert_eq!(on_disk(&app_state, "a.kt").await, A, "nothing was saved");
    }

    /// Closing a tab only hides; quitting is what asks about the unsaved file.
    #[gpui::test]
    async fn quit_still_prompts_for_a_dirty_file_whose_tab_was_closed(cx: &mut TestAppContext) {
        let app_state = setup(cx).await;
        let mut win = open_window(&app_state, cx).await;
        let editor = win.open_edited("a.kt").await;
        win.hide(&editor).await;
        assert!(!win.cx.has_pending_prompt());

        let quit = win.close(CloseIntent::Quit);
        assert_eq!(win.prompt().as_deref(), Some(HIDDEN_A));
        win.cx.simulate_prompt_answer("Cancel");
        assert!(
            !quit.await.expect("the quit runs"),
            "cancelling keeps the app"
        );
        win.cx.run_until_parked();
        assert!(!win.cx.has_pending_prompt());
        assert!(is_dirty(&editor, &mut win.cx));
    }

    /// A close and a kill of one buffer in one turn: the kill wins, and the buffer is asked about
    /// once (by the kill), never by a save prompt of the close.
    #[gpui::test]
    async fn a_close_and_a_kill_of_one_buffer_in_one_turn_ask_once(cx: &mut TestAppContext) {
        let app_state = setup(cx).await;
        let mut win = open_window(&app_state, cx).await;
        let editor = win.open_edited("a.kt").await;
        let id = win
            .cx
            .update(|_, cx| live::id_for_item(&editor, cx).expect("the file is listed"));
        let workspace = win.workspace.clone();

        let pane = workspace.read_with(&win.cx, |workspace, _| workspace.active_pane().clone());
        let (closing, killing) = win.cx.update(|window, cx| {
            let closing = pane.update(cx, |pane, cx| {
                pane.close_item_by_id(editor.item_id(), SaveIntent::Close, window, cx)
            });
            let killing = live::kill(id, &workspace, window, cx);
            (closing, killing)
        });
        win.cx.run_until_parked();
        assert!(!win.cx.has_pending_prompt(), "the close never prompts");
        let question = workspace.read_with(&win.cx, |workspace, cx| {
            workspace
                .active_modal::<bongos_minibuffer::ReadKeyView>(cx)
                .map(|view| view.read(cx).prompt_text().to_string())
        });
        assert!(
            question.is_some_and(|text| text.contains("has unsaved changes")),
            "the kill asks once"
        );
        win.cx.simulate_keystrokes("d");
        win.cx.run_until_parked();
        closing.await.expect("the close runs");
        killing.await.expect("the kill runs");
        win.cx.run_until_parked();

        assert!(!win.cx.has_pending_prompt(), "nothing is asked twice");
        let asked_again = workspace.read_with(&win.cx, |workspace, cx| {
            workspace
                .active_modal::<bongos_minibuffer::ReadKeyView>(cx)
                .is_some()
        });
        assert!(!asked_again);
        assert!(win.rows().is_empty(), "the kill won: the buffer is gone");
    }
}
