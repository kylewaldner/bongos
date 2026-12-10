//! `SIGTERM` and `SIGHUP` through a fake signal source: the app quits with no prompt, the quit
//! writes every unsaved buffer to its recovery file and flushes the workspace rows, and no buffer
//! is saved to its file.

use std::path::PathBuf;

use editor::{Editor, MultiBuffer};
use gpui::{AppContext as _, TestAppContext};
use language::{Capability, Point};
use util::path;
use workspace::{CloseIntent, WorkspaceDb};

use crate::Signal;
use crate::session_tests::{
    Harness, init_harness, open_editor, open_window, session, set_server_enabled,
};

/// The texts of the recovery files.
fn recovered(harness: &Harness) -> Vec<String> {
    std::fs::read_dir(harness.recovery_dir())
        .expect("a recovery file was written")
        .map(|entry| {
            let contents = std::fs::read(entry.unwrap().path()).unwrap();
            serde_json::from_slice::<crate::RecoveryRecord>(&contents)
                .expect("a whole record")
                .text
        })
        .collect()
}

/// Raises `signal` while a buffer has an edit younger than the debounce, checks what happens
/// before the quit, then quits as the platform does when asked to and checks what is left.
async fn quit_on_signal(
    signal: Signal,
    before_quit: impl FnOnce(&Harness, &mut TestAppContext),
    cx: &mut TestAppContext,
) -> Harness {
    let (app_state, harness) = init_harness(cx).await;
    assert!(
        !harness.signals.is_started(),
        "nothing is installed while off"
    );

    set_server_enabled(true, cx);
    assert!(harness.signals.is_started());
    // While the server is off again a signal does what it does by default.
    set_server_enabled(false, cx);
    harness.signals.raise(signal);
    assert_eq!(*harness.defaults.lock().unwrap(), vec![signal]);
    assert_eq!(harness.quits.get(), 0);
    set_server_enabled(true, cx);

    let window = open_window(&app_state, cx).await;
    let (_editor, buffer) = open_editor(&window, "a.txt", cx).await;
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "edited ")], None, cx));
    cx.run_until_parked();

    // The window's workspace row is still waiting on its throttle.
    let rows = cx.update(|cx| WorkspaceDb::global(cx));
    let fs = app_state.fs.clone();
    let recent = rows
        .recent_project_workspaces_ungrouped(fs.as_ref())
        .await
        .unwrap();
    assert!(recent.is_empty(), "no row yet: {recent:?}");

    harness.signals.raise(signal);
    cx.run_until_parked();
    assert_eq!(harness.quits.get(), 1, "the signal asks the app to quit");
    assert!(!cx.has_pending_prompt(), "with no prompt");
    let recent = rows
        .recent_project_workspaces_ungrouped(fs.as_ref())
        .await
        .unwrap();
    assert_eq!(recent.len(), 1, "the window's row is flushed");
    assert_eq!(recent[0].paths.paths(), [PathBuf::from(path!("/root"))]);
    assert_eq!(
        recovered(&harness),
        ["edited alpha\nsecond\n"],
        "the edit is written before the debounce"
    );

    before_quit(&harness, cx);
    cx.quit();

    assert_eq!(recovered(&harness), ["edited alpha\nsecond\n"]);

    let on_disk = app_state
        .fs
        .load(path!("/root/a.txt").as_ref())
        .await
        .unwrap();
    assert_eq!(
        on_disk, "alpha\nsecond\n",
        "the buffer is not saved to its file"
    );
    harness
}

#[gpui::test]
async fn test_sigterm_quits_and_keeps_unsaved_edits(cx: &mut TestAppContext) {
    let harness = quit_on_signal(Signal::Terminate, |_, _| {}, cx).await;
    assert!(harness.exits.lock().unwrap().is_empty());
}

#[gpui::test]
async fn test_sigterm_keeps_an_edit_made_through_a_closed_multibuffer_tab(cx: &mut TestAppContext) {
    let (app_state, harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let _first = open_window(&app_state, cx).await;
    let second = open_window(&app_state, cx).await;
    let project = second
        .workspace
        .read_with(cx, |workspace, _| workspace.project().clone());
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer(PathBuf::from(path!("/root/a.txt")), cx)
        })
        .await
        .unwrap();

    // Only a multibuffer tab of the second window shows the buffer, and the edit is made there.
    let workspace = second.workspace.clone();
    let excerpt_buffer = buffer.clone();
    second
        .window
        .update(cx, |_, window, cx| {
            let multibuffer = cx.new(|cx| {
                let end = excerpt_buffer.read(cx).max_point();
                let mut multibuffer = MultiBuffer::new(Capability::ReadWrite);
                multibuffer.set_excerpts_for_buffer(excerpt_buffer, [Point::zero()..end], 0, cx);
                multibuffer
            });
            let editor =
                cx.new(|cx| Editor::for_multibuffer(multibuffer, Some(project), window, cx));
            workspace.update(cx, |workspace, cx| {
                workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx);
            });
        })
        .unwrap();
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "edited ")], None, cx));
    cx.run_until_parked();

    // Closing the second window hands the dirty buffer to the shared project, with no prompt.
    let close = second
        .window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.prepare_to_close(CloseIntent::CloseWindow, window, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert!(close.await.unwrap());
    second
        .window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    drop(second);
    drop(workspace);
    cx.run_until_parked();
    session(cx).read_with(cx, |session, cx| {
        assert!(!session.retained_buffers().contains(&buffer));
        assert_eq!(session.dirty_buffers(cx), std::slice::from_ref(&buffer));
    });

    harness.signals.raise(Signal::Terminate);
    cx.run_until_parked();
    assert_eq!(harness.quits.get(), 1);
    assert_eq!(
        recovered(&harness),
        ["edited alpha\nsecond\n"],
        "the kept buffer gets a recovery file"
    );
    let on_disk = app_state
        .fs
        .load(path!("/root/a.txt").as_ref())
        .await
        .unwrap();
    assert_eq!(
        on_disk, "alpha\nsecond\n",
        "the buffer is not saved to its file"
    );
}

#[gpui::test]
async fn test_sighup_quits_and_a_second_signal_exits_at_once(cx: &mut TestAppContext) {
    let harness = quit_on_signal(
        Signal::Hangup,
        |harness, cx| {
            // A second signal arrives while the quit hooks run.
            let signals = harness.signals.clone();
            cx.update(|cx| {
                cx.on_app_quit(move |_| {
                    signals.raise(Signal::Terminate);
                    async {}
                })
                .detach();
            });
        },
        cx,
    )
    .await;
    assert_eq!(*harness.exits.lock().unwrap(), vec![128 + 15]);
    assert_eq!(harness.quits.get(), 1);
}
