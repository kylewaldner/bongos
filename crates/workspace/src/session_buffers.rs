//! The buffers a long-lived session keeps open, lent to the crates that cannot
//! depend on the session itself.
//!
//! The session installs a provider while it is active; with none installed
//! (the default) every caller sees no buffers, so nothing changes. The buffer
//! switcher can read the session's recency through it, and closing a window
//! reads it so that unsaved edits held only by the session are never dropped
//! without a prompt. A buffer the buffer layer also keeps hidden is asked about
//! by the save prompt instead (see `buffers::hidden_dirty_items`), so a close
//! asks about it once.

use std::rc::Rc;

use gpui::{App, Entity, Global};
use language::Buffer;

/// What the session lends: the buffers it keeps, and a way to let go of some.
pub trait SessionBuffers: 'static {
    /// Every buffer the session keeps, the most recently shown first.
    fn buffers_by_recency(&self, cx: &App) -> Vec<Entity<Buffer>>;

    /// Stops keeping `buffers`, after the user chose to discard their unsaved
    /// edits.
    fn discard(&self, buffers: &[Entity<Buffer>], cx: &mut App);

    /// Stops keeping `buffer`, which was killed, and forgets when it was shown. Its unsaved
    /// edits, if any, are ones the kill was answered to lose.
    fn forget_killed(&self, buffer: &Entity<Buffer>, cx: &mut App);
}

struct GlobalSessionBuffers(Rc<dyn SessionBuffers>);

impl Global for GlobalSessionBuffers {}

/// Installs the session's provider, or removes it with `None`.
pub fn set_session_buffers(provider: Option<Rc<dyn SessionBuffers>>, cx: &mut App) {
    match provider {
        Some(provider) => cx.set_global(GlobalSessionBuffers(provider)),
        None => {
            if cx.has_global::<GlobalSessionBuffers>() {
                cx.remove_global::<GlobalSessionBuffers>();
            }
        }
    }
}

/// The installed provider, if a session is active.
pub fn session_buffers(cx: &App) -> Option<Rc<dyn SessionBuffers>> {
    cx.try_global::<GlobalSessionBuffers>()
        .map(|global| global.0.clone())
}

/// The session's buffers, the most recently shown first; empty with no session.
pub fn session_buffers_by_recency(cx: &App) -> Vec<Entity<Buffer>> {
    session_buffers(cx)
        .map(|provider| provider.buffers_by_recency(cx))
        .unwrap_or_default()
}

/// Tells the session, if one is active, that `buffer` was killed.
pub fn forget_killed_session_buffer(buffer: &Entity<Buffer>, cx: &mut App) {
    if let Some(provider) = session_buffers(cx) {
        provider.forget_killed(buffer, cx);
    }
}

#[derive(Default)]
struct OutlivesWindows(bool);

impl Global for OutlivesWindows {}

/// Says whether the process keeps running once its last window closed. While it does, closing
/// the last window keeps that window in the session on every platform (so the next window
/// reopens its layout), and asks nothing about buffers the session keeps, since they stay.
pub fn set_outlives_windows(outlives: bool, cx: &mut App) {
    cx.default_global::<OutlivesWindows>().0 = outlives;
}

/// Whether the process keeps running once its last window closed; false unless set.
pub fn outlives_windows(cx: &App) -> bool {
    cx.try_global::<OutlivesWindows>()
        .is_some_and(|outlives| outlives.0)
}

#[derive(Default)]
struct QuitAnswered(bool);

impl Global for QuitAnswered {}

/// Says that the person already answered what quitting does with every unsaved buffer (saved
/// them, discarded them, or chose to keep them in recovery files), so closing the workspaces for
/// the quit asks nothing more.
pub fn set_quit_answered(answered: bool, cx: &mut App) {
    cx.default_global::<QuitAnswered>().0 = answered;
}

/// Whether the quit under way was already answered; false unless set.
pub fn quit_answered(cx: &App) -> bool {
    cx.try_global::<QuitAnswered>()
        .is_some_and(|answered| answered.0)
}
