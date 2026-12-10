//! The window commands across real windows: a new window on the same project and buffer, closing
//! one or the others without a prompt or a lost edit, the last close keeping the app running,
//! moving to another window in recency order, and the window list.

use std::path::PathBuf;

use bongos_emacs::actions::UniversalArgument;
use bongos_minibuffer::SessionView;
use bongos_work::{Focus, WorkDirs};
use editor::Editor;
use editor::actions::Undo;
use gpui::{
    AnyWindowHandle, AppContext as _, BorrowAppContext as _, Entity, Focusable as _, KeyBinding,
    TestAppContext, VisualTestContext, WindowHandle,
};
use language::Buffer;
use util::path;
use workspace::dock::DockPosition;
use workspace::dock::test::TestPanel;
use workspace::{MultiWorkspace, OpenResult, Workspace};
use zed_actions::minibuffer;

use crate::session::editor_buffer;
use crate::session_tests::{init_harness, open_editor, open_window, session, set_server_enabled};
use crate::survival_tests::{window_count, wire};
use crate::windows::{Close, CloseOthers, List, New, Other, rows};

/// Gives every new workspace a panel in its left dock, as the app gives every window its panels.
fn add_left_panels(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.observe_new(|workspace: &mut Workspace, window, cx| {
            let Some(window) = window else {
                return;
            };
            let panel = cx.new(|cx| TestPanel::new(DockPosition::Left, 100, cx));
            workspace.add_panel(panel, window, cx);
        })
        .detach();
    });
}

fn windows(cx: &mut TestAppContext) -> Vec<WindowHandle<MultiWorkspace>> {
    cx.update(|cx| {
        cx.windows()
            .into_iter()
            .filter_map(|window| window.downcast::<MultiWorkspace>())
            .collect()
    })
}

/// Runs `window::New` in `window` and returns the window it opened.
fn new_window(
    window: WindowHandle<MultiWorkspace>,
    cx: &mut TestAppContext,
) -> WindowHandle<MultiWorkspace> {
    let before = windows(cx);
    cx.dispatch_action(window.into(), New);
    cx.run_until_parked();
    let opened = windows(cx)
        .into_iter()
        .filter(|window| !before.contains(window))
        .collect::<Vec<_>>();
    assert_eq!(opened.len(), 1, "New opens one window");
    opened[0]
}

fn active_workspace(
    window: WindowHandle<MultiWorkspace>,
    cx: &mut TestAppContext,
) -> Entity<Workspace> {
    window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap()
}

/// The active editor of the window and the buffer it shows.
fn active_editor(
    window: WindowHandle<MultiWorkspace>,
    cx: &mut TestAppContext,
) -> Option<(Entity<Editor>, Entity<Buffer>)> {
    window
        .read_with(cx, |multi_workspace, cx| {
            let item = multi_workspace.workspace().read(cx).active_item(cx)?;
            let buffer = editor_buffer(item.as_ref(), cx)?;
            Some((item.act_as::<Editor>(cx)?, buffer))
        })
        .unwrap()
}

fn left_dock(
    window: WindowHandle<MultiWorkspace>,
    cx: &mut TestAppContext,
) -> (bool, Option<String>) {
    let workspace = active_workspace(window, cx);
    workspace.read_with(cx, |workspace, cx| {
        let dock = workspace.left_dock().read(cx);
        (
            dock.is_open(),
            dock.active_panel()
                .map(|panel| panel.persistent_name().to_string()),
        )
    })
}

fn edit(
    window: WindowHandle<MultiWorkspace>,
    editor: &Entity<Editor>,
    text: &str,
    cx: &mut TestAppContext,
) {
    window
        .update(cx, |_, window, cx| {
            editor.update(cx, |editor, cx| editor.insert(text, window, cx))
        })
        .unwrap();
    cx.run_until_parked();
}

async fn window_with_editor(
    app_state: &std::sync::Arc<workspace::AppState>,
    cx: &mut TestAppContext,
) -> (OpenResult, Entity<Editor>, Entity<Buffer>) {
    let window = open_window(app_state, cx).await;
    let (editor, buffer) = open_editor(&window, "a.txt", cx).await;
    (window, editor, buffer)
}

#[gpui::test]
async fn test_new_shows_the_same_item_and_docks_and_edits_appear_in_both(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    add_left_panels(cx);
    let (window, editor, buffer) = window_with_editor(&app_state, cx).await;
    let source = window.window;
    window
        .workspace
        .update_in_window(source, cx, |workspace, window, cx| {
            workspace.toggle_dock(DockPosition::Left, window, cx);
        });
    window
        .window
        .update(cx, |_, window, cx| {
            window.focus(&editor.focus_handle(cx), cx)
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(left_dock(source, cx), (true, Some("TestPanel".to_string())));

    let opened = new_window(source, cx);

    let (copy, shown) = active_editor(opened, cx).expect("the new window shows an editor");
    assert_eq!(shown, buffer, "the same buffer");
    assert_ne!(copy, editor, "an editor of its own");
    assert_eq!(left_dock(opened, cx), (true, Some("TestPanel".to_string())));
    let project = |window, cx: &mut TestAppContext| {
        active_workspace(window, cx).read_with(cx, |workspace, _| workspace.project().clone())
    };
    assert_eq!(project(opened, cx), project(source, cx), "the same project");
    let most_recent = session(cx).read_with(cx, |session, cx| session.windows_by_recency(cx));
    assert_eq!(
        most_recent.first(),
        Some(&opened),
        "the new window is the most recent"
    );

    edit(opened, &copy, "new ", cx);
    assert_eq!(
        editor.read_with(cx, |editor, cx| editor.text(cx)),
        "new alpha\nsecond\n"
    );
    edit(source, &editor, "old ", cx);
    assert_eq!(
        copy.read_with(cx, |editor, cx| editor.text(cx)),
        "new old alpha\nsecond\n"
    );
}

trait UpdateInWindow {
    fn update_in_window(
        &self,
        window: WindowHandle<MultiWorkspace>,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut Workspace, &mut gpui::Window, &mut gpui::Context<Workspace>),
    );
}

impl UpdateInWindow for Entity<Workspace> {
    fn update_in_window(
        &self,
        window: WindowHandle<MultiWorkspace>,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut Workspace, &mut gpui::Window, &mut gpui::Context<Workspace>),
    ) {
        window
            .update(cx, |_, window, cx| {
                self.update(cx, |workspace, cx| f(workspace, window, cx))
            })
            .unwrap();
    }
}

#[gpui::test]
async fn test_new_with_no_item_opens_an_empty_pane_on_the_same_project(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let window = open_window(&app_state, cx).await;
    let source = window.window;
    window
        .workspace
        .update_in_window(source, cx, |workspace, window, cx| {
            let pane = workspace.active_pane().clone();
            window.focus(&pane.read(cx).focus_handle(cx), cx);
        });
    cx.run_until_parked();

    let opened = new_window(source, cx);
    let workspace = active_workspace(opened, cx);
    workspace.read_with(cx, |workspace, cx| {
        assert!(workspace.active_item(cx).is_none(), "an empty pane");
        assert_eq!(workspace.project(), window.workspace.read(cx).project());
    });
}

#[gpui::test]
async fn test_closing_a_window_with_a_dirty_buffer_neither_prompts_nor_loses_text(
    cx: &mut TestAppContext,
) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let _wiring = wire(cx);
    let (window, editor, buffer) = window_with_editor(&app_state, cx).await;
    let source = window.window;
    let opened = new_window(source, cx);
    let (copy, _) = active_editor(opened, cx).unwrap();
    edit(opened, &copy, "unsaved ", cx);
    assert!(buffer.read_with(cx, |buffer, _| buffer.is_dirty()));

    cx.dispatch_action(opened.into(), Close);
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt(), "no save prompt");
    assert_eq!(windows(cx), vec![source]);
    assert_eq!(
        editor.read_with(cx, |editor, cx| editor.text(cx)),
        "unsaved alpha\nsecond\n"
    );

    // The last window goes too, and the session keeps the edit.
    drop(copy);
    window
        .window
        .update(cx, |_, window, cx| {
            window.focus(&editor.focus_handle(cx), cx)
        })
        .unwrap();
    cx.dispatch_action(source.into(), Close);
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt(), "no save prompt");
    assert_eq!(window_count(cx), 0);
    let retained = session(cx).read_with(cx, |session, _| session.retained_buffers().to_vec());
    assert_eq!(retained, vec![buffer.clone()]);
    assert_eq!(
        buffer.read_with(cx, |buffer, _| buffer.text()),
        "unsaved alpha\nsecond\n"
    );
}

#[gpui::test]
async fn test_close_others_leaves_one_and_a_window_opening_meanwhile(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let _wiring = wire(cx);
    let (window, _editor, buffer) = window_with_editor(&app_state, cx).await;
    let source = window.window;
    let second = new_window(source, cx);
    let (copy, _) = active_editor(second, cx).unwrap();
    edit(second, &copy, "unsaved ", cx);
    drop(copy);
    new_window(source, cx);
    assert_eq!(window_count(cx), 3);

    cx.dispatch_action(source.into(), CloseOthers);
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt(), "no save prompt");
    assert_eq!(windows(cx), vec![source]);
    assert_eq!(
        buffer.read_with(cx, |buffer, _| buffer.text()),
        "unsaved alpha\nsecond\n"
    );

    // A window that starts opening before the others close stays.
    let other = new_window(source, cx);
    other
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(New), cx);
            window.dispatch_action(Box::new(CloseOthers), cx);
        })
        .unwrap();
    cx.run_until_parked();
    let open = windows(cx);
    assert_eq!(
        open.len(),
        2,
        "the invoking window and the one that opened meanwhile"
    );
    assert!(open.contains(&other));
    assert!(!open.contains(&source));
}

#[gpui::test]
async fn test_close_of_the_last_window_does_not_quit(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let wiring = wire(cx);
    let (window, _editor, buffer) = window_with_editor(&app_state, cx).await;
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "unsaved ")], None, cx));

    cx.dispatch_action(window.window.into(), Close);
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert_eq!(window_count(cx), 0);
    assert_eq!(wiring.quits.get(), 0, "the app keeps running");
    assert!(session(cx).read_with(cx, |session, _| session.is_enabled()));
}

#[gpui::test]
async fn test_buffer_undo_history_is_shared_by_windows(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let (window, editor, _buffer) = window_with_editor(&app_state, cx).await;
    let source = window.window;
    let opened = new_window(source, cx);
    let (copy, _) = active_editor(opened, cx).unwrap();

    edit(source, &editor, "typed ", cx);
    assert_eq!(
        copy.read_with(cx, |editor, cx| editor.text(cx)),
        "typed alpha\nsecond\n"
    );
    opened
        .update(cx, |_, window, cx| {
            copy.update(cx, |editor, cx| editor.undo(&Undo, window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        editor.read_with(cx, |editor, cx| editor.text(cx)),
        "alpha\nsecond\n",
        "an undo in the new window undoes the edit made in the first"
    );
}

#[gpui::test]
async fn test_window_commands_do_nothing_with_the_server_off(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    let (window, _editor, _buffer) = window_with_editor(&app_state, cx).await;

    cx.dispatch_action(window.window.into(), New);
    cx.run_until_parked();
    assert_eq!(window_count(cx), 1);
    cx.dispatch_action(window.window.into(), Close);
    cx.run_until_parked();
    assert_eq!(window_count(cx), 1);
    cx.dispatch_action(window.window.into(), Other);
    cx.dispatch_action(window.window.into(), List);
    cx.run_until_parked();
    assert_eq!(window_count(cx), 1);
}

/// Makes `window` the most recent window, as if it had just been focused.
fn make_front(window: WindowHandle<MultiWorkspace>, cx: &mut TestAppContext) {
    session(cx).update(cx, |session, cx| session.bring_to_front(window, cx));
    cx.run_until_parked();
}

fn recency(cx: &mut TestAppContext) -> Vec<WindowHandle<MultiWorkspace>> {
    session(cx).read_with(cx, |session, cx| session.windows_by_recency(cx))
}

/// Focuses the editor of the window, where the keys of a test go.
fn focus_editor(
    window: WindowHandle<MultiWorkspace>,
    editor: &Entity<Editor>,
    cx: &mut TestAppContext,
) {
    window
        .update(cx, |_, window, cx| {
            window.focus(&editor.focus_handle(cx), cx)
        })
        .unwrap();
    cx.run_until_parked();
}

/// Three windows, each showing `a.txt` in a focused editor, ordered by recency as `[c, b, a]`
/// (`c` is the most recent).
async fn three_windows(
    app_state: &std::sync::Arc<workspace::AppState>,
    cx: &mut TestAppContext,
) -> [(WindowHandle<MultiWorkspace>, Entity<Editor>); 3] {
    let mut opened = Vec::new();
    for _ in 0..3 {
        let (window, editor, _) = window_with_editor(app_state, cx).await;
        focus_editor(window.window, &editor, cx);
        opened.push((window.window, editor));
    }
    for (window, _) in &opened {
        make_front(*window, cx);
    }
    let mut opened = opened.into_iter();
    [
        opened.next().unwrap(),
        opened.next().unwrap(),
        opened.next().unwrap(),
    ]
}

#[gpui::test]
async fn test_other_cycles_in_recency_order(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let [(a, _), (b, _), (c, _)] = three_windows(&app_state, cx).await;
    assert_eq!(recency(cx), vec![c, b, a]);

    // Focusing a window makes it the most recent, so `Other` goes back and forth between the two
    // most recent windows.
    cx.dispatch_action(c.into(), Other);
    cx.run_until_parked();
    assert_eq!(recency(cx), vec![b, c, a]);
    cx.dispatch_action(b.into(), Other);
    cx.run_until_parked();
    assert_eq!(recency(cx), vec![c, b, a]);
    assert_eq!(window_count(cx), 3, "no window opens or closes");
}

#[gpui::test]
async fn test_other_with_a_prefix_picks_that_window_of_the_recency_order(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    cx.update(|cx| {
        bongos_minibuffer::init(cx);
        bongos_emacs::init(cx);
        cx.bind_keys([
            KeyBinding::new("ctrl-u", UniversalArgument, Some("Editor")),
            KeyBinding::new("f3", Other, None),
        ]);
    });
    set_server_enabled(true, cx);
    let [(a, _), (b, _), (c, _)] = three_windows(&app_state, cx).await;
    assert_eq!(recency(cx), vec![c, b, a]);

    let mut in_c = VisualTestContext::from_window(c.into(), cx);
    in_c.simulate_keystrokes("ctrl-u 2 f3");
    in_c.run_until_parked();
    assert_eq!(recency(cx), vec![b, c, a], "C-u 2 picks the second window");

    let mut in_b = VisualTestContext::from_window(b.into(), cx);
    in_b.simulate_keystrokes("ctrl-u 3 f3");
    in_b.run_until_parked();
    assert_eq!(recency(cx), vec![a, b, c], "C-u 3 picks the third window");

    let mut in_a = VisualTestContext::from_window(a.into(), cx);
    in_a.simulate_keystrokes("ctrl-u 4 f3");
    in_a.run_until_parked();
    assert_eq!(
        recency(cx),
        vec![a, b, c],
        "no fourth window: nothing changes"
    );
}

#[gpui::test]
async fn test_other_with_one_window_does_nothing(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let (window, _editor, _buffer) = window_with_editor(&app_state, cx).await;
    let only = window.window;
    make_front(only, cx);

    cx.dispatch_action(only.into(), Other);
    cx.run_until_parked();
    assert_eq!(recency(cx), vec![only]);
    assert_eq!(window_count(cx), 1);
}

/// Opens three windows showing `a.txt`, `b.txt` and `b.txt` in recency order `[first, second,
/// third]` and opens the window list in `first`. Returns the windows and the context of `first`.
async fn open_list(
    app_state: &std::sync::Arc<workspace::AppState>,
    cx: &mut TestAppContext,
) -> (
    [WindowHandle<MultiWorkspace>; 3],
    Entity<Workspace>,
    VisualTestContext,
) {
    let mut windows = Vec::new();
    let mut first_workspace = None;
    for name in ["a.txt", "b.txt", "b.txt"] {
        let window = open_window(app_state, cx).await;
        let (editor, _) = open_editor(&window, name, cx).await;
        focus_editor(window.window, &editor, cx);
        first_workspace.get_or_insert_with(|| window.workspace.clone());
        windows.push(window.window);
    }
    for window in windows.iter().rev() {
        make_front(*window, cx);
    }
    let [first, second, third] = [windows[0], windows[1], windows[2]];
    assert_eq!(recency(cx), vec![first, second, third]);
    let mut in_first = VisualTestContext::from_window(first.into(), cx);
    in_first.dispatch_action(List);
    in_first.run_until_parked();
    ([first, second, third], first_workspace.unwrap(), in_first)
}

/// Raising a window as a preview moves the input to it, so a test gives it back to the window
/// the list is open in, as the user does by clicking it, before it sends keys.
fn return_to_list(window: WindowHandle<MultiWorkspace>, cx: &mut TestAppContext) {
    window
        .update(cx, |_, window, _| {
            window.activate_window();
        })
        .unwrap();
    cx.run_until_parked();
}

fn init_work(app_state: &std::sync::Arc<workspace::AppState>, cx: &mut TestAppContext) {
    cx.update(|cx| {
        bongos_minibuffer::init(cx);
        cx.update_global::<settings::SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![crate::windows::HOST.to_string()]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
        bongos_work::init(
            app_state.fs.clone(),
            WorkDirs {
                root: PathBuf::from(path!("/work")),
                worktrees: PathBuf::from(path!("/work-trees")),
                locations: None,
                projects: None,
            },
            cx,
        );
    });
}

#[gpui::test]
async fn test_list_shows_one_row_per_window_with_its_item_and_task(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    init_work(&app_state, cx);
    set_server_enabled(true, cx);
    let (windows, workspace, in_first) = open_list(&app_state, cx).await;
    let mut in_first = in_first;
    assert!(
        workspace.read_with(&in_first, |workspace, cx| workspace
            .active_modal::<SessionView>(cx)
            .is_some()),
        "the list is open"
    );
    let labels = |cx: &mut VisualTestContext, workspace: &Entity<Workspace>| -> Vec<String> {
        let current: AnyWindowHandle = windows[0].into();
        cx.read(|cx| {
            rows(current, workspace.read(cx), cx)
                .iter()
                .map(|row| row.primary.to_string())
                .collect()
        })
    };

    assert_eq!(
        labels(&mut in_first, &workspace),
        ["a.txt — no task", "b.txt — no task", "b.txt — no task"]
    );
    let focus = in_first.read(|cx| Focus::global(cx).expect("work init creates the focus"));
    focus.update(&mut in_first, |focus, cx| {
        focus.set(Some("t1".to_string()), cx)
    });
    in_first.run_until_parked();
    assert_eq!(
        labels(&mut in_first, &workspace),
        ["a.txt — t1", "b.txt — t1", "b.txt — t1"]
    );
}

#[gpui::test]
async fn test_list_enter_focuses_the_chosen_window(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    init_work(&app_state, cx);
    set_server_enabled(true, cx);
    let (windows, _workspace, mut in_first) = open_list(&app_state, cx).await;
    let [first, _second, third] = windows;

    // The second row is selected first; the next one is the third window.
    return_to_list(first, cx);
    in_first.dispatch_action(minibuffer::SelectNext);
    in_first.run_until_parked();
    in_first.dispatch_action(minibuffer::Confirm);
    in_first.run_until_parked();

    assert_eq!(recency(cx).first(), Some(&third));
    assert_ne!(recency(cx).first(), Some(&first));
    assert_eq!(window_count(cx), 3, "RET closes nothing");
}

#[gpui::test]
async fn test_list_m_o_close_closes_the_chosen_window(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    init_work(&app_state, cx);
    set_server_enabled(true, cx);
    let _wiring = wire(cx);
    let (windows, _workspace, mut in_first) = open_list(&app_state, cx).await;
    let [first, second, third] = windows;

    // The second row is selected first.
    return_to_list(first, cx);
    in_first.dispatch_action(minibuffer::Actions);
    in_first.run_until_parked();
    in_first.simulate_keystrokes("c");
    in_first.run_until_parked();

    assert!(!cx.has_pending_prompt(), "no save prompt");
    let open = recency(cx);
    assert_eq!(open.len(), 2);
    assert!(!open.contains(&second), "the chosen window is closed");
    assert!(open.contains(&first) && open.contains(&third));
}

mod perf_tests {
    use std::time::{Duration, Instant};

    use super::*;

    /// How long `window::New` may take to show its first frame.
    const BUDGET: Duration = Duration::from_millis(200);

    #[gpui::test]
    async fn test_new_window_first_frame_within_200_ms(cx: &mut TestAppContext) {
        let (app_state, _harness) = init_harness(cx).await;
        set_server_enabled(true, cx);
        let (window, _editor, buffer) = window_with_editor(&app_state, cx).await;

        let mut best = Duration::MAX;
        for _ in 0..3 {
            let start = Instant::now();
            // Running until parked draws the new window's first frame.
            let opened = new_window(window.window, cx);
            best = best.min(start.elapsed());
            assert_eq!(
                active_editor(opened, cx).map(|(_, shown)| shown),
                Some(buffer.clone())
            );
        }
        assert!(
            best < BUDGET,
            "window::New took {best:?} to its first frame"
        );
    }
}
