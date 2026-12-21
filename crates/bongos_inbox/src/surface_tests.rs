//! The inbox view as a buffer: it is in `inbox-mode`, and after its window is deleted with
//! `C-x 0` it is still a buffer that `C-x b` lists and shows again.

use bongos_buffers_core::live;
use bongos_navigation::actions::SwitchBuffer;
use bongos_window::actions::{DeleteWindow, SplitWindowRight};
use gpui::{TestAppContext, UpdateGlobal as _};
use settings::SettingsStore;
use workspace::MinibufferRouting;
use zed_actions::minibuffer;

use super::view_tests::{open_view, views};
use super::*;

#[gpui::test]
async fn the_inbox_is_listed_in_the_buffer_switcher_after_its_window_is_deleted(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let env = super::badge_tests::env(cx).await;
    cx.update(|cx| {
        bongos_emacs::init(cx);
        bongos_navigation::init(cx);
        bongos_buffers_core::init(cx);
        bongos_window::init(cx);
        bongos_buffers::init(cx);
        cx.default_global::<MinibufferRouting>();
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.buffers.get_or_insert_default().enabled = Some(true);
                content.minibuffer.get_or_insert_default().enabled_for =
                    Some(vec!["switch_buffer".to_string()]);
            });
        });
        set_clock(super::view_tests::fixed_now, cx);
    });
    let mut win = super::badge_tests::window(cx, &env, false).await;

    // The inbox in its own window, as `C-x 3` and `inbox: open` make it.
    win.cx.dispatch_action(SplitWindowRight);
    win.cx.run_until_parked();
    let view = open_view(&mut win);
    let mode = view.read_with(&win.cx, |view, cx| {
        workspace::item::Item::major_mode(view, cx)
    });
    assert_eq!(
        mode.map(|mode| mode.to_string()),
        Some("inbox-mode".to_string())
    );
    assert!(win.cx.update(|_, cx| {
        live::list(cx)
            .iter()
            .any(|row| row.mode.as_str() == "inbox-mode")
    }));

    // What `C-x 0` runs.
    win.cx.dispatch_action(DeleteWindow);
    win.cx.run_until_parked();
    assert!(
        win.cx.update(|_, cx| {
            live::list(cx)
                .iter()
                .any(|row| row.mode.as_str() == "inbox-mode")
        }),
        "the buffer outlives its window"
    );

    // What `C-x b` runs.
    win.cx.dispatch_action(SwitchBuffer);
    win.cx.run_until_parked();
    win.cx.simulate_input("inbox");
    win.cx.run_until_parked();
    win.cx.dispatch_action(minibuffer::Confirm);
    win.cx.run_until_parked();

    assert_eq!(views(&win).len(), 1, "shown again");
}
