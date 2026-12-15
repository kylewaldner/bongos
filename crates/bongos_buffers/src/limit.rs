//! Limits on what hidden buffers keep, checked after each buffer switch while `buffers.enabled`
//! is on.
//!
//! When more hidden buffers hold a live process than `buffers.max_hidden_live_processes`, the
//! minibuffer asks whether to kill the oldest of them; yes kills it through `buffer: kill buffer`
//! (which asks again only when that buffer would lose more). No is remembered until the count
//! rises above what it was when refused, and forgotten once the count falls below the limit.
//! Nothing is killed without asking, and one question is open at a time. A buffer counts as it is
//! at the switch, so one whose process started while it was hidden counts too.
//!
//! Hidden clean file buffers beyond `buffers.keep_parsed_hidden_files`, oldest first, release
//! their parsed state and reload from disk when shown (see [`crate::kinds::file::release`]).

use bongos_buffers_core::{
    live::{self, BufferRow, LiveBuffersEvent},
    settings::LiveBuffersSettings,
};
use bongos_buffers_model::{
    BufferId,
    limit::{HiddenFile, over_limit, release_plan},
};
use bongos_minibuffer::{ReadKey, ReadKeyView, read_key};
use gpui::{AnyWindowHandle, App, Entity, Global, WeakEntity, Window};
use settings::Settings as _;
use workspace::Workspace;

use crate::kinds::file;

/// The minibuffer host of the limit question.
pub const HOST: &str = "buffer_limit";

/// The key that kills the oldest hidden live buffer.
pub const YES_KEY: char = 'y';
/// The key that keeps it, and the question's default.
pub const NO_KEY: char = 'n';

/// The question asked when `hidden` hidden buffers hold processes, above `limit`, naming the
/// oldest of them.
pub fn limit_question(hidden: usize, limit: usize, oldest: &str) -> String {
    format!(
        "{hidden} hidden buffers hold processes (limit {limit}); kill the oldest, {oldest}? (y or n)"
    )
}

/// The open limit question: the window and workspace it was asked in, its prompt and its number.
struct OpenQuestion {
    number: usize,
    window: AnyWindowHandle,
    workspace: WeakEntity<Workspace>,
    view: WeakEntity<ReadKeyView>,
}

#[derive(Default)]
struct LimitState {
    /// The limit question, when one was opened and not yet answered or cancelled.
    open: Option<OpenQuestion>,
    /// The hidden live count when the question was last answered no.
    refused_at: Option<usize>,
    /// How many times the question was asked.
    asked: usize,
    /// How many prompts of the question were made, opened or not; numbers each one.
    prompts: usize,
}

impl Global for LimitState {}

/// Runs the limit checks after each buffer switch.
pub(crate) fn init(cx: &mut App) {
    cx.set_global(LimitState::default());
    if let Some(subscription) = live::subscribe(cx, |event, cx| {
        if let LiveBuffersEvent::Changed(id) = event {
            changed(*id, cx);
        }
    }) {
        subscription.detach();
    }
}

/// How many times the limit question was asked since [`init`].
pub fn times_asked(cx: &App) -> usize {
    cx.try_global::<LimitState>().map_or(0, |state| state.asked)
}

/// Whether the limit question is still open: its window is open and its prompt is the workspace's
/// modal. A question whose window closed, or whose prompt never opened, is not open, so it can be
/// asked again.
fn question_open(cx: &mut App) -> bool {
    let Some(open) = cx.global::<LimitState>().open.as_ref() else {
        return false;
    };
    let (window, workspace, view) = (open.window, open.workspace.clone(), open.view.clone());
    let shown = |(workspace, view): (Entity<Workspace>, Entity<ReadKeyView>)| {
        workspace.read(cx).active_modal::<ReadKeyView>(cx) == Some(view)
    };
    let still_open = cx.windows().contains(&window)
        && workspace.upgrade().zip(view.upgrade()).is_some_and(shown);
    if !still_open {
        cx.global_mut::<LimitState>().open = None;
    }
    still_open
}

/// Every hidden buffer that holds a live process and is not being killed, most recent first.
fn hidden_live(rows: &[BufferRow], cx: &App) -> Vec<BufferId> {
    rows.iter()
        .filter(|row| row.live && row.shown_in.is_empty() && !live::is_killing(row.id, cx))
        .map(|row| row.id)
        .collect()
}

/// A change of buffer `id` is a switch when it is now the most recent buffer and a pane shows it.
fn changed(id: BufferId, cx: &mut App) {
    if !live::enabled(cx) {
        return;
    }
    let rows = live::list(cx);
    let Some(top) = rows.first() else {
        return;
    };
    if top.id != id {
        return;
    }
    let Some(window) = top.shown_in.first().copied() else {
        return;
    };
    release_parsed(&rows, cx);
    check_processes(&rows, window, cx);
}

/// Releases the hidden clean file buffers beyond `buffers.keep_parsed_hidden_files`.
fn release_parsed(rows: &[BufferRow], cx: &mut App) {
    let keep = LiveBuffersSettings::get_global(cx).keep_parsed_hidden_files;
    let hidden: Vec<HiddenFile> = rows
        .iter()
        .filter(|row| row.shown_in.is_empty() && file::is_parsed(row.id, cx))
        .filter(|row| !live::is_killing(row.id, cx))
        .map(|row| HiddenFile {
            id: row.id,
            dirty: row.dirty,
        })
        .collect();
    for id in release_plan(&hidden, keep) {
        file::release(id, cx);
    }
}

/// Asks, in `window`, whether to kill the oldest hidden live buffer when there are too many.
fn check_processes(rows: &[BufferRow], window: AnyWindowHandle, cx: &mut App) {
    let limit = LiveBuffersSettings::get_global(cx).max_hidden_live_processes;
    let hidden = hidden_live(rows, cx);
    let state = cx.global_mut::<LimitState>();
    if hidden.len() < limit {
        state.refused_at = None;
    }
    let Some(oldest) = over_limit(&hidden, limit) else {
        return;
    };
    if state.refused_at.is_some_and(|count| hidden.len() <= count) {
        return;
    }
    if question_open(cx) {
        return;
    }
    let Some(name) = rows
        .iter()
        .find(|row| row.id == oldest)
        .map(|row| &row.name)
    else {
        return;
    };
    let question = limit_question(hidden.len(), limit, name);
    let Some(workspace) = live::views_of(rows[0].id, cx)
        .into_iter()
        .find(|(shown_in, _, _)| *shown_in == window)
        .and_then(|(_, workspace, _)| workspace.upgrade())
    else {
        return;
    };
    let weak = workspace.downgrade();
    let state = cx.global_mut::<LimitState>();
    state.prompts += 1;
    let number = state.prompts;
    let opened = window.update(cx, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            let before = workspace.active_modal::<ReadKeyView>(cx);
            let answer_in = weak.clone();
            // Dismissing the question by opening another modal answers its default, no.
            let prompt = ReadKey::new(HOST, question)
                .inline()
                .key(YES_KEY, "yes")
                .key(NO_KEY, "no")
                .default(NO_KEY)
                .on_answer(move |key, window, cx| {
                    answered(key == YES_KEY, number, oldest, &answer_in, window, cx)
                })
                .on_cancel(move |_, cx| {
                    let state = cx.global_mut::<LimitState>();
                    if state
                        .open
                        .as_ref()
                        .is_some_and(|open| open.number == number)
                    {
                        state.open = None;
                    }
                });
            read_key(workspace, prompt, window, cx);
            // The modal that was open may refuse to close; then the question did not open.
            workspace
                .active_modal::<ReadKeyView>(cx)
                .filter(|view| Some(view) != before.as_ref())
                .map(|view| view.downgrade())
        })
    });
    if let Ok(Some(view)) = opened {
        let state = cx.global_mut::<LimitState>();
        state.asked += 1;
        state.open = Some(OpenQuestion {
            number,
            window,
            workspace: weak,
            view,
        });
    }
}

/// Kills `oldest` through the kill command on yes; on no, remembers the count refused at.
///
/// A late answer of question `number` after a newer question opened does nothing, so the newer
/// question stays open and its answer decides.
fn answered(
    yes: bool,
    number: usize,
    oldest: BufferId,
    workspace: &WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    if cx
        .global::<LimitState>()
        .open
        .as_ref()
        .is_some_and(|open| open.number != number)
    {
        return;
    }
    let refused_at = (!yes).then(|| hidden_live(&live::list(cx), cx).len());
    let state = cx.global_mut::<LimitState>();
    state.open = None;
    if refused_at.is_some() {
        state.refused_at = refused_at;
        return;
    }
    if let Some(workspace) = workspace.upgrade() {
        live::kill(oldest, &workspace, window, cx).detach();
    }
}

#[cfg(test)]
#[path = "limit_tests.rs"]
mod tests;
