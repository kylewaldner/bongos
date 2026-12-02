//! Emacs prefixes in real views with the real Emacs profile keymap: a dead-end sequence echoes
//! `<keys> is undefined` and runs nothing (no cut, no copy, no replace bar), `C-g` in a pending
//! prefix echoes `Quit`, a cursor that cannot move says `End of buffer` or `Beginning of buffer`,
//! and a terminal and the VS Code base keymap keep the old replay. Each view's focus path is
//! checked against the focus paths the ghost guard models (`SHIPPED_CONTEXT_STACKS`), so the guard
//! and the view agree on what an editor or a terminal is.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use editor::{Editor, MultiBufferOffset};
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, KeyContext, TestAppContext,
    VisualTestContext, WindowHandle,
};
use project::Project;
use serde_json::json;
use settings::emacs_ghosts::SHIPPED_CONTEXT_STACKS;
use settings::{BaseKeymap, BaseKeymapContent, MetaModifier, SettingsStore};
use terminal_view::TerminalView;
use workspace::{AppState, MultiWorkspace, OpenOptions, Workspace};

use super::tests::init_keymap_test;

const EDITOR_FIXTURE: &[&str] = &["Workspace", "Pane", "Editor mode=full extension=kt"];
const TERMINAL_FIXTURE: &[&str] = &["Workspace", "Pane", "Terminal"];

type Messages = Rc<RefCell<Vec<String>>>;

/// Every entry of `fixture` (a `KeyContext::parse` source) is in `real`.
fn entry_covers(real: &KeyContext, fixture: &str) -> bool {
    let fixture = KeyContext::parse(fixture).unwrap();
    let mut entries = fixture.primary().into_iter().chain(fixture.secondary());
    entries.all(|entry| match &entry.value {
        Some(value) => real.get(&entry.key) == Some(value),
        None => real.contains(&entry.key),
    })
}

/// Asserts the window's focus path is the guard's fixture `expected`: the same length, each
/// context carrying every entry the fixture has, and `expected` is one of the guard's stacks.
fn assert_fixture_stack(expected: &[&str], cx: &mut VisualTestContext) {
    assert!(
        SHIPPED_CONTEXT_STACKS.contains(&expected),
        "{expected:?} is not one of the guard's stacks"
    );
    let real = cx.update(|window, _| window.context_stack());
    assert_eq!(real.len(), expected.len(), "focus path {real:?}");
    for (real, fixture) in real.iter().zip(expected) {
        assert!(
            entry_covers(real, fixture),
            "focus path {real:?} lacks {fixture:?}"
        );
    }
}

struct Fixture {
    cx: VisualTestContext,
    workspace: Entity<Workspace>,
    messages: Messages,
}

/// Starts the app with the profile keymap of `base`, and a workspace with a window.
async fn start(base: BaseKeymap, cx: &mut TestAppContext) -> (Arc<AppState>, Fixture) {
    let app_state = init_keymap_test(cx);
    let messages: Messages = Rc::default();
    cx.update(|cx| {
        editor::init(cx);
        bongos_emacs::init(cx);
        bongos_minibuffer::init_undefined_keys(cx);
        terminal_view::init(cx);
        let content = match base {
            BaseKeymap::VSCode => BaseKeymapContent::VSCode,
            _ => BaseKeymapContent::Emacs,
        };
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| settings.base_keymap = Some(content));
        });
        assert_eq!(*<BaseKeymap as settings::Settings>::get_global(cx), base);
        let bindings = super::profile_key_bindings(base, false, false, MetaModifier::Alt, cx);
        cx.bind_keys(bindings);
        let sink = messages.clone();
        cx.default_global::<workspace::MinibufferRouting>()
            .set_message_hook(Some(Rc::new(move |_, _, text, _| {
                sink.borrow_mut().push(text.to_string());
                true
            })));
    });
    let project = Project::test(app_state.fs.clone(), ["/root".as_ref()], cx).await;
    let window: WindowHandle<MultiWorkspace> = {
        let project = project.clone();
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx))
    };
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx);
    (
        app_state,
        Fixture {
            cx,
            workspace,
            messages,
        },
    )
}

/// A workspace with a focused editor on `/root/a.kt` (text `text`, caret at `caret`).
async fn editor_fixture(
    base: BaseKeymap,
    text: &str,
    caret: usize,
    cx: &mut TestAppContext,
) -> (Fixture, Entity<Editor>) {
    let (app_state, mut fixture) = start(base, cx).await;
    app_state
        .fs
        .as_fake()
        .insert_tree("/root", json!({ "a.kt": text }))
        .await;
    let workspace = fixture.workspace.clone();
    let item = workspace
        .update_in(&mut fixture.cx, |workspace, window, cx| {
            workspace.open_abs_path(
                PathBuf::from("/root/a.kt"),
                OpenOptions::default(),
                window,
                cx,
            )
        })
        .await
        .unwrap();
    let editor = item.downcast::<Editor>().unwrap();
    fixture.cx.update(|window, cx| {
        editor.update(cx, |editor, cx| {
            editor.change_selections(Default::default(), window, cx, |s| {
                s.select_ranges([MultiBufferOffset(caret)..MultiBufferOffset(caret)])
            });
        });
        window.focus(&editor.focus_handle(cx), cx);
    });
    fixture.cx.run_until_parked();
    (fixture, editor)
}

fn text_of(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> String {
    editor.update(cx, |editor, cx| editor.text(cx))
}

fn pause(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
}

fn select_all(editor: &Entity<Editor>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        editor.update(cx, |editor, cx| {
            editor.select_all(&editor::actions::SelectAll, window, cx)
        })
    });
}

#[gpui::test]
async fn c_x_then_a_pause_cuts_nothing_and_q_is_undefined(cx: &mut TestAppContext) {
    let (mut fixture, editor) = editor_fixture(BaseKeymap::Emacs, "hello", 0, cx).await;
    assert_fixture_stack(EDITOR_FIXTURE, &mut fixture.cx);
    select_all(&editor, &mut fixture.cx);
    fixture.cx.simulate_keystrokes("ctrl-x");
    pause(&mut fixture.cx);
    assert_eq!(text_of(&editor, &mut fixture.cx), "hello");
    assert!(fixture.cx.read_from_clipboard().is_none());
    assert!(fixture.messages.borrow().is_empty());
    fixture.cx.simulate_keystrokes("q");
    fixture.cx.run_until_parked();
    assert_eq!(*fixture.messages.borrow(), ["C-x q is undefined"]);
    assert_eq!(text_of(&editor, &mut fixture.cx), "hello");
}

#[gpui::test]
async fn c_x_c_n_is_undefined_and_does_not_move_down(cx: &mut TestAppContext) {
    let (mut fixture, editor) = editor_fixture(BaseKeymap::Emacs, "one\ntwo", 0, cx).await;
    assert_fixture_stack(EDITOR_FIXTURE, &mut fixture.cx);
    fixture.cx.simulate_keystrokes("ctrl-x ctrl-n");
    fixture.cx.run_until_parked();
    assert_eq!(*fixture.messages.borrow(), ["C-x C-n is undefined"]);
    let head = fixture.cx.update(|_, cx| {
        editor.update(cx, |editor, cx| {
            let display = editor.display_snapshot(cx);
            editor.selections.newest_display(&display).head().row().0
        })
    });
    assert_eq!(head, 0);
}

#[gpui::test]
async fn c_g_after_c_x_quits_and_c_x_c_s_still_saves(cx: &mut TestAppContext) {
    let (mut fixture, editor) = editor_fixture(BaseKeymap::Emacs, "hello", 5, cx).await;
    assert_fixture_stack(EDITOR_FIXTURE, &mut fixture.cx);
    fixture.cx.update(|window, cx| {
        editor.update(cx, |editor, cx| editor.insert("!", window, cx));
    });
    let dirty = |editor: &Entity<Editor>, cx: &mut VisualTestContext| {
        editor.update(cx, |editor, cx| editor.buffer().read(cx).is_dirty(cx))
    };
    assert!(dirty(&editor, &mut fixture.cx));
    fixture.cx.simulate_keystrokes("ctrl-x");
    pause(&mut fixture.cx);
    fixture.cx.simulate_keystrokes("ctrl-g");
    fixture.cx.run_until_parked();
    assert_eq!(*fixture.messages.borrow(), ["Quit"]);
    assert!(dirty(&editor, &mut fixture.cx));
    fixture.cx.simulate_keystrokes("ctrl-x ctrl-s");
    fixture.cx.run_until_parked();
    assert!(!dirty(&editor, &mut fixture.cx));
    assert_eq!(*fixture.messages.borrow(), ["Quit"]);
}

#[gpui::test]
async fn c_c_then_a_pause_copies_nothing(cx: &mut TestAppContext) {
    let (mut fixture, editor) = editor_fixture(BaseKeymap::Emacs, "hello", 0, cx).await;
    assert_fixture_stack(EDITOR_FIXTURE, &mut fixture.cx);
    select_all(&editor, &mut fixture.cx);
    fixture.cx.simulate_keystrokes("ctrl-c");
    pause(&mut fixture.cx);
    assert!(fixture.cx.read_from_clipboard().is_none());
    assert_eq!(text_of(&editor, &mut fixture.cx), "hello");
}

#[gpui::test]
async fn c_h_then_x_opens_no_replace_bar(cx: &mut TestAppContext) {
    let (mut fixture, _editor) = editor_fixture(BaseKeymap::Emacs, "hello", 0, cx).await;
    assert_fixture_stack(EDITOR_FIXTURE, &mut fixture.cx);
    let replace = Rc::new(Cell::new(0usize));
    let counter = replace.clone();
    fixture.workspace.update(&mut fixture.cx, |workspace, _| {
        workspace.register_action(
            move |_, _: &zed_actions::buffer_search::DeployReplace, _, _| {
                counter.set(counter.get() + 1)
            },
        );
    });
    fixture.cx.run_until_parked();
    fixture.cx.simulate_keystrokes("ctrl-h");
    pause(&mut fixture.cx);
    fixture.cx.simulate_keystrokes("x");
    fixture.cx.run_until_parked();
    assert_eq!(replace.get(), 0);
    assert_eq!(*fixture.messages.borrow(), ["C-h x is undefined"]);
}

#[gpui::test]
async fn c_n_and_c_p_at_the_ends_echo_and_open_nothing(cx: &mut TestAppContext) {
    let (mut fixture, editor) = editor_fixture(BaseKeymap::Emacs, "one\ntwo", 7, cx).await;
    assert_fixture_stack(EDITOR_FIXTURE, &mut fixture.cx);
    let items = |fixture: &mut Fixture| {
        fixture
            .workspace
            .update(&mut fixture.cx, |workspace, cx| workspace.items(cx).count())
    };
    let before = items(&mut fixture);
    fixture.cx.simulate_keystrokes("ctrl-n");
    fixture.cx.run_until_parked();
    assert_eq!(*fixture.messages.borrow(), ["End of buffer"]);
    assert_eq!(items(&mut fixture), before);
    assert_eq!(text_of(&editor, &mut fixture.cx), "one\ntwo");

    fixture.messages.borrow_mut().clear();
    fixture.cx.update(|window, cx| {
        editor.update(cx, |editor, cx| {
            editor.change_selections(Default::default(), window, cx, |s| {
                s.select_ranges([MultiBufferOffset(0)..MultiBufferOffset(0)])
            });
        });
    });
    fixture.cx.simulate_keystrokes("ctrl-p");
    fixture.cx.run_until_parked();
    assert_eq!(*fixture.messages.borrow(), ["Beginning of buffer"]);

    // Moving the cursor says nothing.
    fixture.messages.borrow_mut().clear();
    fixture.cx.simulate_keystrokes("ctrl-n");
    fixture.cx.run_until_parked();
    assert!(fixture.messages.borrow().is_empty());
}

#[gpui::test]
async fn a_terminal_replays_c_x_then_a_as_two_inputs(cx: &mut TestAppContext) {
    let (_app_state, mut fixture) = start(BaseKeymap::Emacs, cx).await;
    let workspace = fixture.workspace.clone();
    let project = workspace.read_with(&fixture.cx, |workspace, _| workspace.project().clone());
    let terminal_view: Entity<TerminalView> = fixture.cx.update(|window, cx| {
        let terminal = cx.new(|cx| {
            terminal::TerminalBuilder::new_display_only(
                terminal::terminal_settings::CursorShape::default(),
                terminal::terminal_settings::AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                util::paths::PathStyle::local(),
            )
            .subscribe(cx)
        });
        let view = cx.new(|cx| {
            TerminalView::new(
                terminal,
                workspace.downgrade(),
                None,
                project.downgrade(),
                window,
                cx,
            )
        });
        let pane = workspace.read(cx).active_pane().clone();
        pane.update(cx, |pane, cx| {
            pane.add_item(Box::new(view.clone()), true, true, None, window, cx)
        });
        window.focus(&view.focus_handle(cx), cx);
        view
    });
    fixture.cx.run_until_parked();
    assert_fixture_stack(TERMINAL_FIXTURE, &mut fixture.cx);
    let terminal = terminal_view.read_with(&fixture.cx, |view, _| view.terminal().clone());
    fixture.cx.simulate_keystrokes("ctrl-x a");
    pause(&mut fixture.cx);
    let log = terminal.update(&mut fixture.cx, |terminal, _| terminal.take_input_log());
    assert_eq!(log, vec![vec![0x18u8], b"a".to_vec()]);
    assert!(fixture.messages.borrow().is_empty());
}

#[gpui::test]
async fn the_vscode_base_keymap_still_cuts_after_c_x_and_a_pause(cx: &mut TestAppContext) {
    let (mut fixture, editor) = editor_fixture(BaseKeymap::VSCode, "hello", 0, cx).await;
    assert_fixture_stack(EDITOR_FIXTURE, &mut fixture.cx);
    select_all(&editor, &mut fixture.cx);
    fixture.cx.simulate_keystrokes("ctrl-x");
    pause(&mut fixture.cx);
    assert_eq!(text_of(&editor, &mut fixture.cx), "");
    assert!(fixture.cx.read_from_clipboard().is_some());
    assert!(fixture.messages.borrow().is_empty());
}
