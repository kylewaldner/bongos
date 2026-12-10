//! Zero-window survival: while the session is on (`server.enabled`), the process outlives its
//! windows. Closing the last window quits nothing: the app's quit mode is
//! [`QuitMode::Explicit`], the quit-on-last-window subscription is not bound
//! ([`quit_when_last_window_closes`]), and the close-window hook that asks about live runs is
//! skipped ([`close_window_guard`]), so runs, chats, the session's buffers, the recovery store,
//! the instance lock and its socket all stay. The last window stays in the workspace session on
//! every platform, its row written before it goes, and [`ensure_window`] brings a window back:
//! the dock icon, the command line with no paths and the macOS dock menu's New Window all go
//! through it, and so does a quit with no window open that has something to ask
//! ([`quit_needs_window`]), so its prompts show in that window.
//! While the session is off, everything here does what the app did before.

use std::sync::Arc;

use anyhow::Result;
use gpui::{App, AsyncApp, Global, QuitMode, Subscription, Task, WeakEntity, Window};
use settings::SettingsStore;
use workspace::{AppState, CloseWindowGuard, MultiWorkspace, SerializedWorkspaceLocation};

use crate::Session;

gpui::actions!(
    server,
    [
        /// Focuses the window used most recently, or opens one when none is open.
        EnsureWindow
    ]
);

/// The quit mode the app had before the session turned on, put back when it turns off.
#[derive(Default)]
struct SavedQuitMode(Option<QuitMode>);

impl Global for SavedQuitMode {}

pub(crate) fn init(cx: &mut App) {
    apply(cx);
    cx.observe_global::<SettingsStore>(apply).detach();
    if let Some(session) = Session::global(cx) {
        cx.observe(&session, |_, cx| apply(cx)).detach();
    }
}

/// Whether the process keeps running once its last window closed: while the session is on. The
/// session follows `server.enabled`, and stays on while turning it off is refused because a
/// buffer it holds has unsaved edits, so those edits never go with the last window.
pub fn keeps_running(cx: &App) -> bool {
    Session::global(cx).is_some_and(|session| session.read(cx).is_enabled())
}

/// The quit mode for `keeps_running`, or `None` to leave the app's own mode.
pub fn quit_mode(keeps_running: bool) -> Option<QuitMode> {
    keeps_running.then_some(QuitMode::Explicit)
}

fn apply(cx: &mut App) {
    let keeps_running = keeps_running(cx);
    match quit_mode(keeps_running) {
        Some(mode) => {
            if cx.quit_mode() != mode {
                let previous = cx.quit_mode();
                cx.default_global::<SavedQuitMode>()
                    .0
                    .get_or_insert(previous);
                cx.set_quit_mode(mode);
            }
        }
        None => {
            if let Some(previous) = cx.default_global::<SavedQuitMode>().0.take() {
                cx.set_quit_mode(previous);
            }
        }
    }
    if workspace::outlives_windows(cx) != keeps_running {
        workspace::set_outlives_windows(keeps_running, cx);
    }
}

/// Binds quitting when the last window closed, when `quits` (the platform and its settings say
/// the app quits then) and the process does not keep running. Returns `None` when nothing is
/// bound. The bound callback checks again at each close, so it never quits a process that
/// started keeping running since.
pub fn quit_when_last_window_closes(
    quits: bool,
    quit: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Option<Subscription> {
    if !quits || keeps_running(cx) {
        return None;
    }
    Some(cx.on_window_closed(move |cx, _window_id| {
        if cx.windows().is_empty() && !keeps_running(cx) {
            quit(cx);
        }
    }))
}

/// The close-window hook: `after_lanes` (what closing the last window with live runs does
/// first) while the process does not keep running. While it does, the hook returns false and the
/// window closes as usual: the runs keep running in this process.
pub fn close_window_guard(
    after_lanes: impl Fn(&WeakEntity<MultiWorkspace>, &mut Window, &mut App) -> bool + 'static,
) -> CloseWindowGuard {
    CloseWindowGuard(std::rc::Rc::new(move |multi_workspace, window, cx| {
        !keeps_running(cx) && after_lanes(multi_workspace, window, cx)
    }))
}

/// Whether a quit must bring up a window before it goes on: the process keeps running with no
/// window open, and the quit has something to ask, `asks` (running chats, `confirm_quit`) or a
/// buffer the session holds with unsaved edits. The quit prompts and the save prompt need a
/// window to show in.
pub fn quit_needs_window(asks: bool, cx: &App) -> bool {
    let no_window = !cx
        .windows()
        .iter()
        .any(|window| window.downcast::<MultiWorkspace>().is_some());
    keeps_running(cx)
        && no_window
        && (asks
            || Session::global(cx)
                .is_some_and(|session| !session.read(cx).dirty_buffers(cx).is_empty()))
}

/// Calls `f` each time [`keeps_running`] changes as the session turns on or off. The session
/// notifies on every focus and buffer change, which leave it as it was.
pub fn observe_keeps_running(f: impl Fn(&mut App) + 'static, cx: &mut App) -> Option<Subscription> {
    let session = Session::global(cx)?;
    let last = std::cell::Cell::new(keeps_running(cx));
    Some(cx.observe(&session, move |_, cx| {
        let now = keeps_running(cx);
        if last.replace(now) != now {
            f(cx);
        }
    }))
}

/// A quit that is bringing up a window to ask in.
#[derive(Default)]
struct QuitWindowPending(bool);

impl Global for QuitWindowPending {}

/// Brings up a window for a quit that needs one ([`quit_needs_window`]) through `ensure`, then
/// calls `then` with whether one opened, so the quit goes on in it. Returns false, doing nothing,
/// when the quit does not need a window. A second quit while the first one's window is still
/// coming up is the same quit: it returns true and does nothing more.
pub fn quit_through_window(
    asks: bool,
    ensure: impl FnOnce(&mut App) -> Task<Result<()>>,
    then: impl FnOnce(bool, &mut App) + 'static,
    cx: &mut App,
) -> bool {
    if cx.default_global::<QuitWindowPending>().0 {
        return true;
    }
    if !quit_needs_window(asks, cx) {
        return false;
    }
    cx.default_global::<QuitWindowPending>().0 = true;
    let open = ensure(cx);
    cx.spawn(async move |cx| {
        let opened = open.await.is_ok();
        cx.update(|cx| {
            cx.default_global::<QuitWindowPending>().0 = false;
            then(opened, cx);
        });
    })
    .detach();
    true
}

/// Brings up a window: focuses the window focused most recently, or, with none open, opens one.
/// That reopens the windows the session kept when its last window closed (the last layout);
/// with none kept, `open_fallback` opens one (the app restores the last launch's layout, or
/// opens an empty window when there is none). A failure is logged and returned, so a command
/// line open can report it; the process keeps running either way.
///
/// Two calls at zero windows (a command line open and a dock click) both run on the foreground
/// thread; at worst each opens a window on the shared session, and no buffer is lost.
pub fn ensure_window(
    app_state: Arc<AppState>,
    open_fallback: impl FnOnce(&mut App) -> Task<Result<()>> + 'static,
    cx: &mut App,
) -> Task<Result<()>> {
    if let Some(window) = most_recent_window(cx) {
        let activated = window.update(cx, |_, window, _| window.activate_window());
        if activated.is_ok() {
            return Task::ready(Ok(()));
        }
    }
    let reopen = reopen_session_windows(app_state, cx);
    cx.spawn(async move |cx| {
        let result = match reopen.await {
            Ok(true) => Ok(()),
            Ok(false) => cx.update(open_fallback).await,
            Err(error) => {
                log::error!("reopening the session's last window failed: {error:#}");
                cx.update(open_fallback).await
            }
        };
        if let Err(error) = &result {
            log::error!("opening a window failed, running on without one: {error:#}");
        }
        result
    })
}

/// The open window focused most recently, if any. The platform's active window counts only while
/// it is still open: a platform may report the last window after it closed.
pub(crate) fn most_recent_window(cx: &App) -> Option<gpui::WindowHandle<MultiWorkspace>> {
    let by_recency = Session::global(cx)
        .and_then(|session| session.read(cx).windows_by_recency(cx).first().copied());
    let open = cx.windows();
    by_recency
        .or_else(|| {
            cx.active_window()
                .filter(|active| {
                    open.iter()
                        .any(|window| window.window_id() == active.window_id())
                })
                .and_then(|window| window.downcast::<MultiWorkspace>())
        })
        .or_else(|| {
            cx.windows()
                .into_iter()
                .find_map(|window| window.downcast::<MultiWorkspace>())
        })
}

/// Reopens the local windows this process's workspace session kept. True when one opened, false
/// when the session kept none.
fn reopen_session_windows(app_state: Arc<AppState>, cx: &mut App) -> Task<Result<bool>> {
    let session_id = app_state.session.read(cx).id().to_owned();
    let db = workspace::WorkspaceDb::global(cx);
    cx.spawn(async move |cx: &mut AsyncApp| {
        let locations = workspace::last_session_workspace_locations(
            &db,
            &session_id,
            None,
            app_state.fs.as_ref(),
        )
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|location| matches!(location.location, SerializedWorkspaceLocation::Local))
        .collect::<Vec<_>>();
        if locations.is_empty() {
            return Ok(false);
        }
        let windows = cx.update(|cx| workspace::read_serialized_multi_workspaces(locations, cx));
        let mut opened = false;
        let mut failure = None;
        for window in windows {
            match workspace::restore_multiworkspace(window, app_state.clone(), cx).await {
                Ok(_) => opened = true,
                Err(error) => {
                    log::error!("reopening a window of the session failed: {error:#}");
                    failure = Some(error);
                }
            }
        }
        match failure {
            Some(error) if !opened => Err(error),
            _ => Ok(opened),
        }
    })
}
