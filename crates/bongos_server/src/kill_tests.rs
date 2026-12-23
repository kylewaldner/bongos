//! `buffer: kill` is `buffer::KillBuffer`.

use std::cell::Cell;
use std::rc::Rc;

use bongos_buffers::actions::KillBuffer;
use bongos_minibuffer::ReadKeyView;
use editor::Editor;
use gpui::{Entity, TestAppContext};
use language::Buffer;
use workspace::OpenResult;

use crate::Kill;
use crate::session_tests::{init_harness, open_editor, open_window, set_server_enabled};

fn kill(result: &OpenResult, cx: &mut TestAppContext) {
    cx.dispatch_action(result.window.into(), Kill);
    cx.run_until_parked();
}

/// How many tabs of the window's workspace, in any pane, show `buffer`.
fn tabs_showing(result: &OpenResult, buffer: &Entity<Buffer>, cx: &mut TestAppContext) -> usize {
    result.workspace.read_with(cx, |workspace, cx| {
        workspace
            .items(cx)
            .filter_map(|item| item.act_as::<Editor>(cx))
            .filter(|editor| {
                editor.read(cx).buffer().read(cx).as_singleton().as_ref() == Some(buffer)
            })
            .count()
    })
}

fn open_question(result: &OpenResult, cx: &mut TestAppContext) -> Option<String> {
    result.workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<ReadKeyView>(cx)
            .map(|view| view.read(cx).prompt_text().to_string())
    })
}

#[gpui::test]
async fn test_kill_dispatches_kill_buffer(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let window = open_window(&app_state, cx).await;
    let (_, buffer) = open_editor(&window, "a.txt", cx).await;
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "edited ")], None, cx));
    cx.run_until_parked();
    let dispatched = Rc::new(Cell::new(0));
    let count = dispatched.clone();
    window.workspace.update(cx, |workspace, cx| {
        workspace.register_action(move |_, _: &KillBuffer, _, _| count.set(count.get() + 1));
        // Its listeners are bound when it renders next.
        cx.notify();
    });
    cx.run_until_parked();

    kill(&window, cx);

    assert_eq!(dispatched.get(), 1);
    assert_eq!(open_question(&window, cx), None, "this kill does not ask");
    assert_eq!(tabs_showing(&window, &buffer, cx), 1);
}
