//! Appending text to a named scratch buffer, for output that arrives over time.
//!
//! Each name has one first-in, first-out queue of calls and, while the queue holds calls, one
//! task that drains it. The task inserts at most [`CHUNK_BYTES`] per turn of the main thread and
//! then yields, so input and drawing run between chunks of a large call. The chunks of one call
//! are never interleaved with those of another, and one call is one undo step, except that an
//! edit made between two of its chunks stays a step of its own and the chunks after it make
//! another step. A call only ever goes on in the buffer it started in, or the one a trim made of
//! it: when that buffer is killed, closed or saved to a file, the call stops with [`AppendError::Killed`].
//!
//! A buffer made by the interface is trimmed from the top when an append would take it past
//! `scratch_buffers.append_limit_mb`. A text buffer keeps the text it deletes (so that undo and
//! collaboration work), so deleting the top frees nothing: the trim builds a new buffer with the
//! newest text and puts new editors of it where the old ones were. Undo history from before a
//! trim is lost. A buffer the user made is never trimmed.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::future::poll_fn;
use std::task::Poll;

use bongos_buffers_model::{chunks::chunks, trim::trim_plan};
use editor::{Editor, MultiBufferOffset, scroll::Autoscroll};
use futures::channel::oneshot;
use gpui::{
    AnyWindowHandle, App, AppContext as _, AsyncApp, Entity, Focusable as _, Global, Task,
    WeakEntity, Window,
};
use language::{Buffer, SelectionGoal, TransactionId};
use project::Project;
use settings::Settings as _;
use workspace::{Pane, Workspace};

use crate::registry::{Origin, ScratchBuffers, decorate};
use crate::settings::ScratchBuffersSettings;

/// The most bytes one turn of the main thread inserts.
pub const CHUNK_BYTES: usize = 1024 * 1024;

/// The line a trimmed buffer starts with.
pub const TRIM_MARKER: &str = "[older text trimmed]\n";

const BYTES_PER_MB: usize = 1024 * 1024;

/// Why an append failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppendError {
    /// The buffer was killed before the text went in; the rest of the text was dropped.
    Killed,
    /// The project the buffer belongs to, or would be made in, is gone.
    NoProject,
}

impl fmt::Display for AppendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Killed => write!(f, "the scratch buffer was killed"),
            Self::NoProject => write!(f, "the project of the scratch buffer is closed"),
        }
    }
}

impl std::error::Error for AppendError {}

struct Call {
    text: String,
    workspace: WeakEntity<Workspace>,
    done: oneshot::Sender<Result<(), AppendError>>,
}

struct Queue {
    /// Tells a queue from a later one of the same name, made after a kill.
    id: u64,
    calls: VecDeque<Call>,
}

#[derive(Default)]
struct Queues {
    next_id: u64,
    queues: HashMap<String, Queue>,
}

impl Global for Queues {}

/// Queues `text` for the scratch buffer `name` and starts the name's drain task when none runs.
/// The returned task only reports the result: dropping it does not cancel the append.
pub(crate) fn enqueue(
    workspace: WeakEntity<Workspace>,
    name: String,
    text: String,
    cx: &mut App,
) -> Task<Result<(), AppendError>> {
    let (done, result) = oneshot::channel();
    let call = Call {
        text,
        workspace,
        done,
    };
    let queues = cx.default_global::<Queues>();
    let start = match queues.queues.get_mut(&name) {
        Some(queue) => {
            queue.calls.push_back(call);
            None
        }
        None => {
            let id = queues.next_id;
            queues.next_id += 1;
            queues.queues.insert(
                name.clone(),
                Queue {
                    id,
                    calls: VecDeque::from([call]),
                },
            );
            Some(id)
        }
    };
    if let Some(id) = start {
        cx.spawn(async move |cx| drain(name, id, cx).await).detach();
    }
    cx.background_spawn(async move { result.await.unwrap_or(Err(AppendError::Killed)) })
}

/// Drops the text queued for `name`, failing its callers with [`AppendError::Killed`]. The call
/// being inserted stops at its next chunk.
pub(crate) fn fail_killed(name: &str, cx: &mut App) {
    if !cx.has_global::<Queues>() {
        return;
    }
    let Some(queue) = cx.global_mut::<Queues>().queues.remove(name) else {
        return;
    };
    for call in queue.calls {
        call.done.send(Err(AppendError::Killed)).ok();
    }
}

fn is_live(name: &str, id: u64, cx: &App) -> bool {
    cx.try_global::<Queues>()
        .and_then(|queues| queues.queues.get(name))
        .is_some_and(|queue| queue.id == id)
}

/// The next call of the queue `id`, or `None` when it is empty (the queue is then removed, and
/// the drain task ends) or was killed.
fn next_call(name: &str, id: u64, cx: &mut App) -> Option<Call> {
    if !is_live(name, id, cx) {
        return None;
    }
    let queues = cx.global_mut::<Queues>();
    let call = queues.queues.get_mut(name)?.calls.pop_front();
    if call.is_none() {
        queues.queues.remove(name);
    }
    call
}

async fn drain(name: String, id: u64, cx: &mut AsyncApp) {
    while let Some(call) = cx.update(|cx| next_call(&name, id, cx)) {
        let result = run_call(&name, id, &call.text, &call.workspace, cx).await;
        call.done.send(result).ok();
    }
}

/// Lets the other tasks of the main thread run (and the windows draw) before going on.
async fn yield_now() {
    let mut yielded = false;
    poll_fn(|cx| {
        if yielded {
            Poll::Ready(())
        } else {
            yielded = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    })
    .await
}

/// Where a call's chunks went so far.
#[derive(Default)]
struct CallState {
    /// The buffer the last chunk went into, which the next chunk must go into too.
    buffer: Option<Entity<Buffer>>,
    /// The project of that buffer.
    project: Option<WeakEntity<Project>>,
    /// The undo step the call's chunks join while nothing else is undoable after it.
    group: Option<TransactionId>,
}

async fn run_call(
    name: &str,
    id: u64,
    text: &str,
    workspace: &WeakEntity<Workspace>,
    cx: &mut AsyncApp,
) -> Result<(), AppendError> {
    let mut state = CallState::default();
    let mut parts = chunks(text, CHUNK_BYTES).peekable();
    if parts.peek().is_none() {
        // Empty text still makes the buffer.
        return cx.update(|cx| target(name, workspace, &state, cx).map(|_| ()));
    }
    let mut is_first = true;
    for part in parts {
        if !is_first {
            yield_now().await;
        }
        cx.update(|cx| {
            if !is_live(name, id, cx) {
                return Err(AppendError::Killed);
            }
            insert(name, part, workspace, &mut state, cx)
        })?;
        is_first = false;
    }
    Ok(())
}

/// The buffer `name`, made in `workspace`'s project when missing and the call has not started.
/// Once the call has started, the buffer must be the one its last chunk went into.
fn target(
    name: &str,
    workspace: &WeakEntity<Workspace>,
    state: &CallState,
    cx: &mut App,
) -> Result<(Entity<Buffer>, Origin, Entity<Project>), AppendError> {
    let registry = ScratchBuffers::global(cx).ok_or(AppendError::NoProject)?;
    let entry = registry
        .read(cx)
        .get(name)
        .map(|entry| entry.buffer.clone());
    match (&state.buffer, entry) {
        (None, None) => create(name, workspace, cx)?,
        (None, Some(_)) => {}
        (Some(started), Some(current)) if *started == current => {}
        (Some(_), _) => {
            // The buffer went away in the middle of the call: with its project, or killed,
            // closed or saved to a file. The rest of the text never goes into another buffer.
            let project_alive = state.project.as_ref().is_some_and(|project| {
                project.upgrade().is_some()
                    && !registry
                        .read(cx)
                        .project_windows(project.entity_id(), cx)
                        .is_empty()
            });
            return Err(if project_alive {
                AppendError::Killed
            } else {
                AppendError::NoProject
            });
        }
    }
    let entry = registry.read(cx).get(name).ok_or(AppendError::NoProject)?;
    let project = entry.project.upgrade().ok_or(AppendError::NoProject)?;
    Ok((entry.buffer.clone(), entry.origin, project))
}

fn create(name: &str, workspace: &WeakEntity<Workspace>, cx: &mut App) -> Result<(), AppendError> {
    let workspace = workspace.upgrade().ok_or(AppendError::NoProject)?;
    let window = ScratchBuffers::global(cx)
        .and_then(|registry| registry.read(cx).window_of(workspace.entity_id()))
        .ok_or(AppendError::NoProject)?;
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                ScratchBuffers::create(workspace, name, Origin::Interface, window, cx)
            })
        })
        .ok()
        .flatten()
        .map(|_| ())
        .ok_or(AppendError::NoProject)
}

/// The most bytes an appended buffer may hold, from `scratch_buffers.append_limit_mb`.
fn limit_bytes(cx: &App) -> usize {
    ScratchBuffersSettings::get_global(cx).append_limit_mb as usize * BYTES_PER_MB
}

fn insert(
    name: &str,
    text: &str,
    workspace: &WeakEntity<Workspace>,
    state: &mut CallState,
    cx: &mut App,
) -> Result<(), AppendError> {
    let (mut buffer, origin, project) = target(name, workspace, state, cx)?;
    if origin == Origin::Interface {
        let limit = limit_bytes(cx);
        let len = buffer.read(cx).len();
        if len + text.len() > limit {
            let old_text = buffer.read(cx).text();
            if let Some(plan) = trim_plan(len, text.len(), limit, &old_text) {
                buffer = rebuild(name, &buffer, &old_text, plan.drop_bytes, &project, cx)?;
            }
        }
    }
    if state.buffer.as_ref() != Some(&buffer) {
        // A new buffer (the first chunk, or a trim) has none of the call's undo steps.
        state.group = None;
    }
    let followers = followers(name, cx);
    let group = state.group;
    let group = buffer.update(cx, |buffer, cx| {
        // The chunk joins the call's undo step only when that step is the last one, so an edit
        // made between two chunks stays its own step. Earlier typing never joins the call's
        // step, and later typing never joins the chunk.
        let joins = group.filter(|group| {
            buffer
                .peek_undo_stack()
                .is_some_and(|entry| entry.transaction_id() == *group)
        });
        buffer.finalize_last_transaction();
        let end = buffer.len();
        buffer.start_transaction();
        buffer.edit([(end..end, text)], None, cx);
        let transaction = buffer.end_transaction(cx);
        let group = match joins {
            Some(joins) => {
                buffer.group_until_transaction(joins);
                Some(joins)
            }
            None => transaction,
        };
        buffer.finalize_last_transaction();
        group
    });
    state.group = group;
    state.project = Some(project.downgrade());
    state.buffer = Some(buffer);
    follow(followers, cx);
    Ok(())
}

/// For every editor of `name`, the ids of its cursors that sit at the end of the buffer with
/// nothing selected.
fn followers(name: &str, cx: &mut App) -> Vec<(Entity<Editor>, HashSet<usize>)> {
    let Some(registry) = ScratchBuffers::global(cx) else {
        return Vec::new();
    };
    let editors = registry.read(cx).editors(name, cx);
    editors
        .into_iter()
        .map(|editor| {
            let ids = editor.update(cx, |editor, cx| {
                let snapshot = editor.display_snapshot(cx);
                let end = snapshot.buffer_snapshot().len();
                editor
                    .selections
                    .all::<MultiBufferOffset>(&snapshot)
                    .into_iter()
                    .filter(|selection| selection.is_empty() && selection.head() == end)
                    .map(|selection| selection.id)
                    .collect::<HashSet<_>>()
            });
            (editor, ids)
        })
        .filter(|(_, ids)| !ids.is_empty())
        .collect()
}

/// Moves the following cursors to the new end, scrolling when the newest cursor is one of them.
fn follow(followers: Vec<(Entity<Editor>, HashSet<usize>)>, cx: &mut App) {
    for (editor, ids) in followers {
        editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            let end = snapshot.buffer_snapshot().len();
            let newest = editor.selections.newest_anchor().id;
            let mut selections = editor.selections.all::<MultiBufferOffset>(&snapshot);
            for selection in &mut selections {
                if ids.contains(&selection.id) {
                    selection.start = end;
                    selection.end = end;
                    selection.reversed = false;
                    selection.goal = SelectionGoal::None;
                }
            }
            editor
                .selections
                .change_with(&snapshot, |collection| collection.select(selections));
            if ids.contains(&newest) {
                editor.request_autoscroll(Autoscroll::newest(), cx);
            }
            cx.notify();
        });
    }
}

fn is_open(window: AnyWindowHandle, cx: &mut App) -> bool {
    window.update(cx, |_, _, _| ()).is_ok()
}

/// Replaces the buffer of `name` by a new one holding [`TRIM_MARKER`] and the text of `old` from
/// `drop_bytes` on, with a new editor in place of each editor of `old`. Returns the new buffer.
///
/// The swap is all or nothing: when no open window can hold the new held editor, nothing changes
/// and `old` is returned, so the append goes on untrimmed. A pane of a window that is already
/// closed cannot be changed and keeps its editor of `old` until the window's workspace goes.
fn rebuild(
    name: &str,
    old: &Entity<Buffer>,
    old_text: &str,
    drop_bytes: usize,
    project: &Entity<Project>,
    cx: &mut App,
) -> Result<Entity<Buffer>, AppendError> {
    let registry = ScratchBuffers::global(cx).ok_or(AppendError::NoProject)?;
    let (held, held_window) = {
        let entry = registry.read(cx).get(name).ok_or(AppendError::NoProject)?;
        (entry.editor.clone(), entry.window)
    };
    let mut slots = registry.read(cx).pane_editors(old.entity_id(), cx);
    slots.retain(|(_, window, _)| is_open(*window, cx));
    // The window the new held editor is built in when the old one is in no open pane: the old
    // held editor's, else one that shows the buffer, else any open window of the project.
    let held_in_slot = slots.iter().any(|(_, _, editor)| *editor == held);
    let home = if held_in_slot {
        None
    } else {
        let candidates = std::iter::once(held_window)
            .chain(slots.iter().map(|(_, window, _)| *window))
            .chain(registry.read(cx).project_windows(project.entity_id(), cx))
            .collect::<Vec<_>>();
        match candidates.into_iter().find(|window| is_open(*window, cx)) {
            Some(window) => Some(window),
            None => return Ok(old.clone()),
        }
    };

    let mut text = String::with_capacity(TRIM_MARKER.len() + old_text.len() - drop_bytes);
    text.push_str(TRIM_MARKER);
    text.push_str(&old_text[drop_bytes..]);
    let capability = old.read(cx).capability();
    let buffer = project.update(cx, |project, cx| {
        project.create_local_buffer(&text, Some(language::PLAIN_TEXT.clone()), false, cx)
    });
    drop(text);
    buffer.update(cx, |buffer, cx| {
        buffer.set_discardable(true, cx);
        buffer.set_capability(capability, cx);
    });
    project.update(cx, |project, cx| project.set_fundamental(&buffer, true, cx));
    let map = |offset: usize| {
        offset
            .checked_sub(drop_bytes)
            .map_or(0, |kept| kept + TRIM_MARKER.len())
    };

    // The new held editor first, so that no pane shows the new buffer unless it is registered.
    let mut new_held = match home {
        Some(window) => {
            let ranges = mapped_selections(&held, map, cx);
            let made = window.update(cx, |_, window, cx| {
                new_editor(name, &buffer, project, &ranges, window, cx)
            });
            match made {
                Ok(editor) => Some((editor, window)),
                // Checked open above, in this same turn of the main thread.
                Err(_) => return Ok(old.clone()),
            }
        }
        None => None,
    };
    let mut swaps = Vec::with_capacity(slots.len());
    for (pane, window, old_editor) in slots {
        let ranges = mapped_selections(&old_editor, map, cx);
        let made = window.update(cx, |_, window, cx| {
            new_editor(name, &buffer, project, &ranges, window, cx)
        });
        if let Ok(editor) = made {
            if old_editor == held {
                new_held = Some((editor.clone(), window));
            }
            swaps.push((pane, window, old_editor, editor));
        }
    }
    let Some((editor, window)) = new_held else {
        // The old held editor's window closed in this same turn: nothing is swapped yet.
        return Ok(old.clone());
    };
    registry.update(cx, |this, cx| {
        this.replace_buffer(name, buffer.clone(), editor, window, cx)
    });
    for (pane, window, old_editor, editor) in swaps {
        window
            .update(cx, |_, window, cx| {
                swap_in_pane(&pane, &old_editor, &editor, window, cx)
            })
            .ok();
    }
    Ok(buffer)
}

/// The selections of `editor` as offset ranges (reversed ones backwards), each end mapped by
/// `map`.
fn mapped_selections(
    editor: &Entity<Editor>,
    map: impl Fn(usize) -> usize,
    cx: &mut App,
) -> Vec<(usize, usize)> {
    editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        editor
            .selections
            .all::<MultiBufferOffset>(&snapshot)
            .into_iter()
            .map(|selection| (map(selection.tail().0), map(selection.head().0)))
            .collect()
    })
}

fn new_editor(
    name: &str,
    buffer: &Entity<Buffer>,
    project: &Entity<Project>,
    ranges: &[(usize, usize)],
    window: &mut Window,
    cx: &mut App,
) -> Entity<Editor> {
    let editor = cx.new(|cx| Editor::for_buffer(buffer.clone(), Some(project.clone()), window, cx));
    decorate(&editor, name, cx);
    if !ranges.is_empty() {
        editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            editor.selections.change_with(&snapshot, |collection| {
                collection.select_ranges(
                    ranges
                        .iter()
                        .map(|&(tail, head)| MultiBufferOffset(tail)..MultiBufferOffset(head)),
                )
            });
            editor.request_autoscroll(Autoscroll::newest(), cx);
        });
    }
    editor
}

/// Puts `new` at the index of `old` in `pane` and removes `old`, keeping the active item and
/// the focus.
fn swap_in_pane(
    pane: &Entity<Pane>,
    old: &Entity<Editor>,
    new: &Entity<Editor>,
    window: &mut Window,
    cx: &mut App,
) {
    let focused = old.focus_handle(cx).contains_focused(window, cx);
    let index_of =
        |pane: &Pane, id: gpui::EntityId| pane.items().position(|item| item.item_id() == id);
    pane.update(cx, |pane, cx| {
        let Some(index) = index_of(pane, old.entity_id()) else {
            return;
        };
        let active = pane.active_item().map(|item| item.item_id());
        if active == Some(old.entity_id()) {
            // Activating the new editor first leaves the old one inactive, so removing it moves
            // neither the active item nor the focus.
            pane.add_item_inner(
                Box::new(new.clone()),
                false,
                focused,
                true,
                Some(index),
                true,
                window,
                cx,
            );
            pane.remove_item(old.entity_id(), false, false, window, cx);
        } else {
            pane.remove_item(old.entity_id(), false, false, window, cx);
            pane.add_item_inner(
                Box::new(new.clone()),
                false,
                false,
                false,
                Some(index),
                true,
                window,
                cx,
            );
            // Adding without activating does not shift the active index.
            if let Some(index) = active.and_then(|id| index_of(pane, id)) {
                pane.activate_item(index, false, false, window, cx);
            }
        }
    });
    if focused {
        window.focus(&new.focus_handle(cx), cx);
    }
}

#[cfg(test)]
#[path = "append_tests.rs"]
mod tests;
