//! The quit notice. Scratch buffers are never written to disk and quitting never asks about them;
//! instead one line names the scratch buffers whose text is about to be discarded. The quit
//! command echoes it in the active window before the windows close, and every quit of the app,
//! whoever asks for it, writes it to the log once.

use bongos_buffers_model::notice;
use gpui::App;
use settings::Settings as _;
use workspace::routes_to_minibuffer;

use crate::{ScratchBuffers, ScratchBuffersSettings};

/// The line naming, oldest first, the scratch buffers with more characters than
/// `scratch_buffers.quit_notice_chars`. `None` when there are none or scratch buffers are off.
pub fn quit_notice(cx: &App) -> Option<String> {
    let settings = ScratchBuffersSettings::get_global(cx);
    if !settings.enabled {
        return None;
    }
    let registry = ScratchBuffers::global(cx)?;
    let buffers = registry
        .read(cx)
        .in_creation_order()
        .into_iter()
        .map(|(name, entry)| (name, entry.buffer.read(cx).as_rope().summary().chars))
        .collect::<Vec<_>>();
    notice::quit_notice(&buffers, settings.quit_notice_chars)
}

/// Echoes the quit notice in the active window. Nothing happens without a notice, an active
/// window or an echo area in it, so the line is never logged here: the quit hook logs it.
pub fn announce_quit(cx: &mut App) {
    let Some(line) = quit_notice(cx) else {
        return;
    };
    let Some(window) = cx.active_window() else {
        return;
    };
    window
        .update(cx, |_, window, cx| {
            let has_echo_area = routes_to_minibuffer(bongos_minibuffer::MESSAGES, cx)
                && bongos_minibuffer::minibuffer_for_window(window.window_handle(), cx).is_some();
            if has_echo_area {
                bongos_minibuffer::message(window, cx, line);
            }
        })
        .ok();
}

/// Logs the quit notice once when the app quits.
pub(crate) fn init(cx: &mut App) {
    cx.on_app_quit(|cx| {
        if let Some(line) = quit_notice(cx) {
            log_notice(line);
        }
        async {}
    })
    .detach();
}

fn log_notice(line: String) {
    log::info!("{line}");
    #[cfg(any(test, feature = "test-support"))]
    LOGGED.with(|logged| logged.borrow_mut().push(line));
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static LOGGED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Takes the quit notices logged on this thread so far.
#[cfg(any(test, feature = "test-support"))]
pub fn take_logged_notices() -> Vec<String> {
    LOGGED.with(|logged| std::mem::take(&mut *logged.borrow_mut()))
}

#[cfg(test)]
#[path = "quit_tests.rs"]
mod tests;
