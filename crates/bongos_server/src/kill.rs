//! Killing a buffer across windows.
//!
//! [`Kill`] takes the buffer of the active editor out of every pane of every workspace of every
//! window, and the session stops holding it and deletes its recovery file. A buffer with unsaved
//! changes first asks once, in the window that invoked the kill, whether to save them, discard
//! them or cancel (the default).
//!
//! The answer acts on the buffer as it is when the answer comes, so an edit that landed while
//! the question was open is saved or discarded with the rest. A save or a reload that fails, or a
//! buffer edited again before its tabs start to close, leaves every view as it was. The tabs
//! then close without asking, each pane in a task of its own, so an edit can still land while
//! they close; the kill does not lose it: the session keeps such a buffer, and its recovery
//! file, though its tabs are gone, and the kill says so.
//!
//! Outside an editor of one buffer the kill closes the active item, as `pane::CloseActiveItem`.
//!
//! While `buffers.enabled` is on, [`Kill`] is `buffer::KillBuffer`, so there is one kill path.

use collections::HashSet;
use command_palette_hooks::CommandPaletteFilter;
use gpui::{AnyWindowHandle, App, Context, Entity, Task, TaskExt as _, Window, actions};
use language::Buffer;
use settings::{Settings as _, SettingsStore};
use workspace::{CloseActiveItem, MinibufferMessageKind, Workspace};

use crate::ServerSettings;
use crate::session::Session;
use crate::wait::{active_buffer, buffer_name, close_buffer_everywhere, echo, echo_in};

actions!(
    buffer,
    [
        /// Kills the active buffer: closes it in every window and lets the session stop holding
        /// it, after asking whether to save or discard its unsaved changes when it has some.
        Kill,
    ]
);

/// The minibuffer host of the question about unsaved changes.
const HOST: &str = "kill_buffer";

/// The key that saves the changes and kills the buffer.
pub const SAVE_KEY: char = 's';
/// The key that discards the changes and kills the buffer.
pub const DISCARD_KEY: char = 'd';
/// The key that keeps the buffer, and the question's default.
pub const CANCEL_KEY: char = 'c';

pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &Kill, window, cx| kill(workspace, window, cx));
    })
    .detach();
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

/// Shows [`Kill`] in the command palette only while the server is on.
fn sync_palette(cx: &mut App) {
    let enabled = ServerSettings::get_global(cx).enabled;
    let types = [std::any::TypeId::of::<Kill>()];
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

/// What the user chose to do with the unsaved changes.
#[derive(Clone)]
enum Changes {
    /// The buffer had none when it was killed, or they were saved.
    None,
    /// They were discarded, when the buffer was at this version: a buffer with a file once it was
    /// reloaded, an untitled one when the answer came.
    Discarded(clock::Global),
}

fn kill(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if bongos_buffers_core::live::enabled(cx) {
        window.dispatch_action(Box::new(bongos_buffers::actions::KillBuffer), cx);
        return;
    }
    let Some(buffer) = active_buffer(workspace, cx) else {
        let pane = workspace.active_pane().clone();
        pane.update(cx, |pane, cx| {
            pane.close_active_item(&CloseActiveItem::default(), window, cx)
        })
        .detach_and_log_err(cx);
        return;
    };
    let handle = window.window_handle();
    if !buffer.read(cx).is_dirty() {
        // Deferred: the invoking window is being updated now, so closing its tabs has to wait
        // until this handler returns.
        cx.defer(move |cx| close_and_forget(buffer, Changes::None, handle, cx));
        return;
    }

    let project = workspace.project().downgrade();
    let name = buffer_name(&buffer, cx);
    let question = format!("{name} has unsaved changes; kill it? ");
    let prompt = bongos_minibuffer::ReadKey::new(HOST, question)
        .inline()
        .key(SAVE_KEY, "save")
        .key(DISCARD_KEY, "discard")
        .key(CANCEL_KEY, "cancel")
        .default(CANCEL_KEY)
        .on_answer(move |answer, _, cx| {
            if answer != SAVE_KEY && answer != DISCARD_KEY {
                return;
            }
            let Some(project) = project.upgrade() else {
                return;
            };
            // The buffer is read again: an edit may have landed while the question was open.
            let dirty = buffer.read(cx).is_dirty();
            // What is discarded, once `pending` is done: `None` for a save, the version of the
            // buffer now for an untitled buffer, and its version after the reload otherwise.
            let (pending, discarded) = if !dirty {
                (Task::ready(Ok(())), None)
            } else if answer == SAVE_KEY {
                let save =
                    project.update(cx, |project, cx| project.save_buffer(buffer.clone(), cx));
                (save, None)
            } else if buffer.read(cx).file().is_none() {
                // An untitled buffer has nothing to reload from: its text goes with it, as it is
                // now, and an edit after this is not discarded.
                let version = buffer.read(cx).version();
                (Task::ready(Ok(())), Some(Some(version)))
            } else {
                let reload = project.update(cx, |project, cx| {
                    project.reload_buffers(HashSet::from_iter([buffer.clone()]), false, cx)
                });
                (cx.spawn(async move |_| reload.await.map(drop)), Some(None))
            };
            cx.spawn(async move |cx| {
                let done = pending.await;
                if let Err(error) = done {
                    let failure = if discarded.is_some() {
                        format!("Could not discard changes to {name}: {error}")
                    } else {
                        format!("Could not save {name}: {error}")
                    };
                    echo_in(handle, failure, MinibufferMessageKind::Error, cx);
                    return;
                }
                // A buffer edited while it was saved or reloaded stays open: close_and_forget
                // checks it again.
                cx.update(|cx| {
                    let changes = match discarded {
                        None => Changes::None,
                        Some(version) => {
                            Changes::Discarded(version.unwrap_or_else(|| buffer.read(cx).version()))
                        }
                    };
                    close_and_forget(buffer, changes, handle, cx)
                });
            })
            .detach();
        });
    bongos_minibuffer::read_key(workspace, prompt, window, cx);
}

/// Whether `buffer` holds edits that a kill with `changes` has not dealt with. After a discard
/// that is any edit since the discarded version; a buffer with a file is also still dirty when an
/// edit outlived its reload. A buffer without a file stays dirty when its changes are discarded,
/// as it cannot be reloaded, so only its version tells.
fn edited_since(buffer: &Entity<Buffer>, changes: &Changes, cx: &App) -> bool {
    let buffer = buffer.read(cx);
    match changes {
        Changes::None => buffer.is_dirty(),
        Changes::Discarded(version) => {
            buffer.version().changed_since(version)
                || (buffer.file().is_some() && buffer.is_dirty())
        }
    }
}

/// Closes `buffer` in every window, then lets the session stop holding it.
fn close_and_forget(
    buffer: Entity<Buffer>,
    changes: Changes,
    window: AnyWindowHandle,
    cx: &mut App,
) {
    let name = buffer_name(&buffer, cx);
    // The last check before the tabs close: a clean kill was deferred, so an edit may have
    // landed since the handler read the buffer.
    if edited_since(&buffer, &changes, cx) {
        let text = format!("{name} changed meanwhile; not killed");
        window
            .update(cx, |_, window, cx| {
                echo(window, cx, &text, MinibufferMessageKind::Error)
            })
            .ok();
        return;
    }
    let closed = close_buffer_everywhere(&buffer, cx);
    cx.spawn(async move |cx| {
        if let Err(error) = closed.await {
            log::error!("closing a killed buffer: {error:#}");
            echo_in(
                window,
                format!("Could not close {name}: {error}"),
                MinibufferMessageKind::Error,
                cx,
            );
            return;
        }
        // Forgotten only once no tab shows it, or a tab activated on the way would hold it again.
        let kept = cx.update(|cx| forget(&buffer, &changes, cx));
        if let Err(unsaved) = kept {
            log::warn!("the session keeps a killed buffer edited while it closed: {unsaved}");
            echo_in(
                window,
                format!("{name} was edited while closing; the session keeps it"),
                MinibufferMessageKind::Error,
                cx,
            );
        }
    })
    .detach();
}

/// Lets the session stop holding `buffer`. Refused, with the buffer and its recovery file kept,
/// when it was edited while its tabs closed: only edits the user chose to discard are dropped.
fn forget(
    buffer: &Entity<Buffer>,
    changes: &Changes,
    cx: &mut App,
) -> Result<(), workspace::UnsavedBuffers> {
    let Some(session) = Session::global(cx) else {
        return Ok(());
    };
    let edited = edited_since(buffer, changes, cx);
    let discarded = matches!(changes, Changes::Discarded(_));
    session.update(cx, |session, cx| {
        if discarded && !edited {
            session.kill_discarding(buffer, cx);
            Ok(())
        } else {
            session.kill(buffer, cx)
        }
    })
}
