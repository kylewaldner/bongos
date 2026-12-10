//! Buffers a command-line client waits on (`bongos --wait`, as `$EDITOR`).
//!
//! The open request registers the file buffers it opened as one waiter in the [`WaitRegistry`].
//! Every editor of a waited buffer, in every window, gets the [`WaitBuffer`] addon and so the
//! `wait_buffer` key context. A waited buffer is released once:
//!
//! - [`Finish`] saves it, releases it as completed and closes it in every window;
//! - [`Abort`] releases it as aborted and closes it in every window, after asking whether to
//!   discard its changes when it has some (a discard reloads it from disk first);
//! - closing its last editor any other way releases it as completed.
//!
//! The first of these wins; a finish or an abort that finds the buffer busy with another one only
//! echoes. A waiter answers its client once all its buffers are released: aborted when any of them
//! was aborted, else completed. A client that went away drops its waiter; the buffers stay open and
//! lose the addon unless another waiter still holds them.
//!
//! The registry is only touched on the foreground thread and is never borrowed across an await
//! or a call into another entity.

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use bongos_minibuffer::ReadKey;
use bongos_server_model::WaitOutcome;
use collections::HashSet;
use command_palette_hooks::CommandPaletteFilter;
use editor::{Addon, Editor};
use futures::channel::oneshot;
use gpui::{
    AnyWindowHandle, App, AppContext as _, AsyncApp, BorrowAppContext as _, Context, Entity,
    EntityId, Global, KeyContext, Task, WeakEntity, Window, actions,
};
use language::Buffer;
use settings::{Settings as _, SettingsStore};
use workspace::{MinibufferMessageKind, MinibufferRouting, MultiWorkspace, SaveIntent, Workspace};

use crate::ServerSettings;
use crate::session::{Session, editor_buffer};

actions!(
    buffer,
    [
        /// Saves the buffer a `bongos --wait` client waits on, closes it in every window and lets
        /// the client go on.
        Finish,
        /// Gives up the buffer a `bongos --wait` client waits on: asks before discarding unsaved
        /// changes, closes it in every window and tells the client it was aborted.
        Abort,
    ]
);

/// The key context of an editor whose buffer a client waits on.
pub const KEY_CONTEXT: &str = "wait_buffer";

/// What [`Finish`] and [`Abort`] echo outside a waited buffer.
pub const NOT_WAITED: &str = "Not a --wait buffer";

/// What [`Finish`] and [`Abort`] echo while another finish or abort of the buffer runs.
pub const BUSY: &str = "This --wait buffer is already being finished or aborted";

/// The minibuffer host of the discard question.
const HOST: &str = "wait_buffer";

/// Marks an editor whose buffer a client waits on, for the `wait_buffer` key context.
pub struct WaitBuffer;

impl Addon for WaitBuffer {
    fn extend_key_context(&self, key_context: &mut KeyContext, _: &App) {
        key_context.add(KEY_CONTEXT);
    }

    fn to_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Identifies one waiting client.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WaiterId(u64);

struct Waiter {
    /// The buffers not released yet.
    pending: Vec<EntityId>,
    aborted: bool,
    reply: Option<oneshot::Sender<WaitOutcome>>,
}

struct Waited {
    /// The editors that show the buffer and carry the addon.
    editors: Vec<WeakEntity<Editor>>,
    /// The ticket of the finish or abort that runs, if one does.
    busy: Option<u64>,
}

/// Every waiting client and the buffers it waits on.
#[derive(Default)]
pub struct WaitRegistry {
    next_id: u64,
    waiters: BTreeMap<WaiterId, Waiter>,
    buffers: HashMap<EntityId, Waited>,
}

impl Global for WaitRegistry {}

/// What starting a finish or an abort found.
enum Begin {
    NotWaited,
    Busy,
    Started(u64),
}

/// The effects of a registry change that have to run after the registry is put back.
#[must_use]
#[derive(Default)]
struct Effects {
    strip: Vec<WeakEntity<Editor>>,
    /// Buffers whose wait ended: the session stops holding them unless they have unsaved edits.
    released: Vec<EntityId>,
}

impl Effects {
    fn apply(self, cx: &mut App) {
        session_release(&self.released, cx);
        for editor in self.strip {
            if let Some(editor) = editor.upgrade() {
                editor.update(cx, |editor, cx| {
                    editor.unregister_addon::<WaitBuffer>();
                    cx.notify();
                });
            }
        }
    }
}

pub(crate) fn init(cx: &mut App) {
    cx.set_global(WaitRegistry::default());
    cx.observe_new(|editor: &mut Editor, _, cx| editor_created(editor, cx))
        .detach();
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace
            .register_action(|workspace, _: &Finish, window, cx| finish(workspace, window, cx))
            .register_action(|workspace, _: &Abort, window, cx| abort(workspace, window, cx));
    })
    .detach();
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

/// Shows [`Finish`] and [`Abort`] in the command palette only while the server is on.
fn sync_palette(cx: &mut App) {
    let enabled = ServerSettings::get_global(cx).enabled;
    let types = [
        std::any::TypeId::of::<Finish>(),
        std::any::TypeId::of::<Abort>(),
    ];
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

impl WaitRegistry {
    /// Registers a client waiting on `buffers`. The receiver gets the outcome once every buffer
    /// is released; with no buffers it gets [`WaitOutcome::Completed`] at once. A buffer that no
    /// window shows is released at once, as a closed one is.
    pub fn register(
        buffers: Vec<Entity<Buffer>>,
        cx: &mut App,
    ) -> (WaiterId, oneshot::Receiver<WaitOutcome>) {
        let (reply, outcome) = oneshot::channel();
        let shown = buffers
            .iter()
            .map(|buffer| editors_showing(buffer, cx))
            .collect::<Vec<_>>();

        let (id, effects) = cx.update_global(|registry: &mut WaitRegistry, _| {
            let effects = registry.prune_gone_clients();
            let id = WaiterId(registry.next_id);
            registry.next_id += 1;
            let mut pending = Vec::new();
            for (buffer, editors) in buffers.iter().zip(&shown) {
                let key = buffer.entity_id();
                if pending.contains(&key) {
                    continue;
                }
                pending.push(key);
                let waited = registry.buffers.entry(key).or_insert_with(|| Waited {
                    editors: Vec::new(),
                    busy: None,
                });
                for editor in editors {
                    let weak = editor.downgrade();
                    if !waited.editors.contains(&weak) {
                        waited.editors.push(weak);
                    }
                }
            }
            registry.waiters.insert(
                id,
                Waiter {
                    pending,
                    aborted: false,
                    reply: Some(reply),
                },
            );
            registry.answer_if_done(id);
            (id, effects)
        });
        effects.apply(cx);

        for editor in shown.into_iter().flatten() {
            track_editor(&editor, cx);
            editor.update(cx, |editor, cx| {
                editor.register_addon(WaitBuffer);
                cx.notify();
            });
        }
        for buffer in &buffers {
            if editors_showing(buffer, cx).is_empty() {
                Self::release_closed(buffer.entity_id(), cx);
            }
        }
        (id, outcome)
    }

    /// Drops a waiter whose client went away. Its buffers stay open; those no other waiter holds
    /// lose the addon.
    pub fn drop_waiter(id: WaiterId, cx: &mut App) {
        let effects = cx.update_global(|registry: &mut WaitRegistry, _| registry.remove_waiter(id));
        effects.apply(cx);
    }

    /// Whether a client waits on `buffer`.
    pub fn is_waited(buffer: &Entity<Buffer>, cx: &App) -> bool {
        cx.try_global::<WaitRegistry>()
            .is_some_and(|registry| registry.buffers.contains_key(&buffer.entity_id()))
    }

    /// How many clients wait.
    pub fn waiter_count(cx: &App) -> usize {
        cx.try_global::<WaitRegistry>()
            .map_or(0, |registry| registry.waiters.len())
    }

    /// How many buffers clients wait on.
    pub fn buffer_count(cx: &App) -> usize {
        cx.try_global::<WaitRegistry>()
            .map_or(0, |registry| registry.buffers.len())
    }

    fn begin(buffer: &Entity<Buffer>, cx: &mut App) -> Begin {
        if !cx.has_global::<WaitRegistry>() {
            return Begin::NotWaited;
        }
        cx.update_global(|registry: &mut WaitRegistry, _| {
            let ticket = registry.next_id;
            let Some(waited) = registry.buffers.get_mut(&buffer.entity_id()) else {
                return Begin::NotWaited;
            };
            if waited.busy.is_some() {
                return Begin::Busy;
            }
            waited.busy = Some(ticket);
            registry.next_id += 1;
            Begin::Started(ticket)
        })
    }

    /// Ends the finish or abort holding `ticket` without releasing the buffer.
    fn end(buffer: EntityId, ticket: u64, cx: &mut App) {
        cx.update_global(|registry: &mut WaitRegistry, _| {
            if let Some(waited) = registry.buffers.get_mut(&buffer)
                && waited.busy == Some(ticket)
            {
                waited.busy = None;
            }
        });
    }

    /// Whether the finish or abort holding `ticket` still owns `buffer`.
    fn owns(buffer: EntityId, ticket: u64, cx: &App) -> bool {
        cx.try_global::<WaitRegistry>().is_some_and(|registry| {
            registry
                .buffers
                .get(&buffer)
                .is_some_and(|waited| waited.busy == Some(ticket))
        })
    }

    /// Releases `buffer` for the finish or abort holding `ticket`. False when the buffer was
    /// released some other way meanwhile.
    fn release_owned(buffer: EntityId, ticket: u64, outcome: WaitOutcome, cx: &mut App) -> bool {
        let effects = cx.update_global(|registry: &mut WaitRegistry, _| {
            let owned = registry
                .buffers
                .get(&buffer)
                .is_some_and(|waited| waited.busy == Some(ticket));
            owned.then(|| registry.release(buffer, outcome))
        });
        match effects {
            Some(effects) => {
                effects.apply(cx);
                true
            }
            None => false,
        }
    }

    /// Releases `buffer` as completed when no editor shows it any more, even while a finish or
    /// abort of it runs (that one then finds it released and does nothing).
    fn release_closed(buffer: EntityId, cx: &mut App) {
        if !cx.has_global::<WaitRegistry>() {
            return;
        }
        let effects = cx.update_global(|registry: &mut WaitRegistry, _| {
            let waited = registry.buffers.get_mut(&buffer)?;
            waited.editors.retain(|editor| editor.upgrade().is_some());
            if !waited.editors.is_empty() {
                return None;
            }
            Some(registry.release(buffer, WaitOutcome::Completed))
        });
        if let Some(effects) = effects {
            effects.apply(cx);
        }
    }

    /// Takes `buffer` out of every waiter, answering those it was the last of.
    fn release(&mut self, buffer: EntityId, outcome: WaitOutcome) -> Effects {
        let mut effects = Effects::default();
        if let Some(waited) = self.buffers.remove(&buffer) {
            effects.strip = waited.editors;
            effects.released.push(buffer);
        }
        let holders = self
            .waiters
            .iter()
            .filter(|(_, waiter)| waiter.pending.contains(&buffer))
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        for id in holders {
            if let Some(waiter) = self.waiters.get_mut(&id) {
                waiter.pending.retain(|pending| *pending != buffer);
                if outcome == WaitOutcome::Aborted {
                    waiter.aborted = true;
                }
            }
            self.answer_if_done(id);
        }
        effects
    }

    /// Answers and removes the waiter once none of its buffers is pending.
    fn answer_if_done(&mut self, id: WaiterId) {
        let done = self
            .waiters
            .get(&id)
            .is_some_and(|waiter| waiter.pending.is_empty());
        if !done {
            return;
        }
        if let Some(mut waiter) = self.waiters.remove(&id) {
            let outcome = if waiter.aborted {
                WaitOutcome::Aborted
            } else {
                WaitOutcome::Completed
            };
            if let Some(reply) = waiter.reply.take() {
                reply.send(outcome).ok();
            }
        }
    }

    fn remove_waiter(&mut self, id: WaiterId) -> Effects {
        let mut effects = Effects::default();
        let Some(waiter) = self.waiters.remove(&id) else {
            return effects;
        };
        for buffer in waiter.pending {
            let held = self
                .waiters
                .values()
                .any(|other| other.pending.contains(&buffer));
            if !held && let Some(waited) = self.buffers.remove(&buffer) {
                effects.strip.extend(waited.editors);
            }
        }
        effects
    }

    /// Drops the waiters whose client stopped listening without saying so.
    fn prune_gone_clients(&mut self) -> Effects {
        let gone = self
            .waiters
            .iter()
            .filter(|(_, waiter)| {
                waiter
                    .reply
                    .as_ref()
                    .is_none_or(|reply| reply.is_canceled())
            })
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        let mut effects = Effects::default();
        for id in gone {
            effects.strip.extend(self.remove_waiter(id).strip);
        }
        effects
    }
}

/// Closes every item that shows `buffer` as its one buffer, in every pane of every workspace of
/// every window, with [`SaveIntent::Skip`]: nothing prompts and nothing is saved, so unsaved
/// changes survive only in the buffer entity itself. Callers save, reload or otherwise make sure
/// the text is safe first (or rely on the session holding the buffer). Each pane then shows the
/// item it showed before. The task ends when every pane is done.
pub fn close_buffer_everywhere(buffer: &Entity<Buffer>, cx: &mut App) -> Task<Result<()>> {
    let mut closes = Vec::new();
    for window in cx.windows() {
        let Some(handle) = window.downcast::<MultiWorkspace>() else {
            continue;
        };
        let buffer = buffer.clone();
        let tasks = handle.update(cx, |multi_workspace, window, cx| {
            let panes = multi_workspace
                .workspaces()
                .flat_map(|workspace| workspace.read(cx).panes().to_vec())
                .collect::<Vec<_>>();
            let mut tasks = Vec::new();
            for pane in panes {
                let ids = pane
                    .read(cx)
                    .items()
                    .filter(|item| editor_buffer(item.as_ref(), cx).as_ref() == Some(&buffer))
                    .map(|item| item.item_id())
                    .collect::<Vec<_>>();
                if ids.is_empty() {
                    continue;
                }
                tasks.push(pane.update(cx, |pane, cx| {
                    pane.close_items(window, cx, SaveIntent::Skip, &|id| ids.contains(&id))
                }));
            }
            tasks
        });
        if let Ok(tasks) = tasks {
            closes.extend(tasks);
        }
    }
    cx.spawn(async move |_| {
        for close in closes {
            close.await?;
        }
        Ok(())
    })
}

/// The editors in panes of every window that show `buffer` as their one buffer.
fn editors_showing(buffer: &Entity<Buffer>, cx: &App) -> Vec<Entity<Editor>> {
    let mut editors = Vec::new();
    for window in cx.windows() {
        let Some(handle) = window.downcast::<MultiWorkspace>() else {
            continue;
        };
        let Ok(multi_workspace) = handle.read(cx) else {
            continue;
        };
        for workspace in multi_workspace.workspaces() {
            for pane in workspace.read(cx).panes() {
                for item in pane.read(cx).items() {
                    let Some(editor) = item.act_as::<Editor>(cx) else {
                        continue;
                    };
                    let shows =
                        editor.read(cx).buffer().read(cx).as_singleton().as_ref() == Some(buffer);
                    if shows && !editors.contains(&editor) {
                        editors.push(editor);
                    }
                }
            }
        }
    }
    editors
}

/// Releases the editor's buffer as completed once the last editor showing it is gone.
fn track_editor(editor: &Entity<Editor>, cx: &mut App) {
    let Some(buffer) = editor.read(cx).buffer().read(cx).as_singleton() else {
        return;
    };
    let buffer = buffer.entity_id();
    cx.observe_release(editor, move |_, cx| {
        cx.defer(move |cx| WaitRegistry::release_closed(buffer, cx));
    })
    .detach();
}

/// Gives a new editor of a waited buffer the addon.
fn editor_created(editor: &mut Editor, cx: &mut Context<Editor>) {
    if !editor.mode().is_full() {
        return;
    }
    let Some(buffer) = editor.buffer().read(cx).as_singleton() else {
        return;
    };
    let key = buffer.entity_id();
    if !cx
        .try_global::<WaitRegistry>()
        .is_some_and(|registry| registry.buffers.contains_key(&key))
    {
        return;
    }
    let weak = cx.weak_entity();
    let tracked = cx.update_global(|registry: &mut WaitRegistry, _| {
        let Some(waited) = registry.buffers.get_mut(&key) else {
            return false;
        };
        if !waited.editors.contains(&weak) {
            waited.editors.push(weak);
        }
        true
    });
    if !tracked {
        return;
    }
    editor.register_addon(WaitBuffer);
    cx.on_release(move |_, cx| {
        cx.defer(move |cx| WaitRegistry::release_closed(key, cx));
    })
    .detach();
}

/// The buffer of the workspace's active editor, when it shows one.
pub(crate) fn active_buffer(workspace: &Workspace, cx: &App) -> Option<Entity<Buffer>> {
    workspace
        .active_item(cx)
        .and_then(|item| editor_buffer(item.as_ref(), cx))
}

pub(crate) fn buffer_name(buffer: &Entity<Buffer>, cx: &App) -> String {
    buffer
        .read(cx)
        .file()
        .map(|file| file.file_name(cx).to_string())
        .unwrap_or_else(|| "untitled".to_string())
}

pub(crate) fn echo(window: &mut Window, cx: &mut App, text: &str, kind: MinibufferMessageKind) {
    MinibufferRouting::message(window, cx, text, kind);
}

pub(crate) fn echo_in(
    window: AnyWindowHandle,
    text: String,
    kind: MinibufferMessageKind,
    cx: &mut AsyncApp,
) {
    cx.update_window(window, |_, window, cx| echo(window, cx, &text, kind))
        .ok();
}

/// Starts a finish or abort of the active buffer, echoing when there is none to start.
fn begin(
    workspace: &Workspace,
    window: &mut Window,
    cx: &mut App,
) -> Option<(Entity<Buffer>, u64)> {
    let Some(buffer) = active_buffer(workspace, cx) else {
        echo(window, cx, NOT_WAITED, MinibufferMessageKind::Message);
        return None;
    };
    match WaitRegistry::begin(&buffer, cx) {
        Begin::NotWaited => {
            echo(window, cx, NOT_WAITED, MinibufferMessageKind::Message);
            None
        }
        Begin::Busy => {
            echo(window, cx, BUSY, MinibufferMessageKind::Message);
            None
        }
        Begin::Started(ticket) => Some((buffer, ticket)),
    }
}

/// Lets the session stop holding the `released` buffers, except those with unsaved edits.
fn session_release(released: &[EntityId], cx: &mut App) {
    if released.is_empty() {
        return;
    }
    let Some(session) = Session::global(cx) else {
        return;
    };
    session.update(cx, |session, cx| {
        let held = session
            .retained_buffers()
            .iter()
            .filter(|buffer| released.contains(&buffer.entity_id()))
            .cloned()
            .collect::<Vec<_>>();
        for buffer in held {
            if let Err(unsaved) = session.release(&buffer, cx) {
                log::info!("the session keeps a released --wait buffer: {unsaved}");
            }
        }
    });
}

/// Releases the owned buffer with `outcome`, closes it in every window and lets the session stop
/// holding it.
fn release_and_close(
    buffer: Entity<Buffer>,
    ticket: u64,
    outcome: WaitOutcome,
    window: AnyWindowHandle,
    cx: &mut App,
) {
    if !WaitRegistry::release_owned(buffer.entity_id(), ticket, outcome, cx) {
        return;
    }
    let closed = close_buffer_everywhere(&buffer, cx);
    cx.spawn(async move |cx| {
        if let Err(error) = closed.await {
            log::error!("closing a released --wait buffer: {error:#}");
            echo_in(
                window,
                format!("Could not close the buffer: {error}"),
                MinibufferMessageKind::Error,
                cx,
            );
            return;
        }
        // Closing the last tab made another item active, which the session may have taken for
        // a use of the buffer; it is released now that no tab shows it.
        let key = buffer.entity_id();
        drop(buffer);
        cx.update(|cx| session_release(&[key], cx));
    })
    .detach();
}

fn finish(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some((buffer, ticket)) = begin(workspace, window, cx) else {
        return;
    };
    let project = workspace.project().clone();
    let window = window.window_handle();
    let key = buffer.entity_id();
    let name = buffer_name(&buffer, cx);
    let save = if buffer.read(cx).is_dirty() {
        project.update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
    } else {
        Task::ready(Ok(()))
    };
    cx.spawn(async move |_, cx| {
        let saved = save.await;
        let failure = match saved {
            Err(error) => Some(format!("Could not save {name}: {error}")),
            Ok(()) if cx.update(|cx| buffer.read(cx).is_dirty()) => {
                Some(format!("{name} changed while saving; not finished"))
            }
            Ok(()) => None,
        };
        if let Some(failure) = failure {
            cx.update(|cx| WaitRegistry::end(key, ticket, cx));
            echo_in(window, failure, MinibufferMessageKind::Error, cx);
            return;
        }
        cx.update(|cx| release_and_close(buffer, ticket, WaitOutcome::Completed, window, cx));
    })
    .detach();
}

fn abort(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some((buffer, ticket)) = begin(workspace, window, cx) else {
        return;
    };
    let handle = window.window_handle();
    if !buffer.read(cx).is_dirty() {
        // The invoking window is being updated now, so closing the tab there waits until the
        // action is done.
        cx.defer(move |cx| release_and_close(buffer, ticket, WaitOutcome::Aborted, handle, cx));
        return;
    }

    let key = buffer.entity_id();
    let project = workspace.project().downgrade();
    let name = buffer_name(&buffer, cx);
    let question = format!("Discard changes to {name}? ");
    let prompt = ReadKey::new(HOST, question)
        .inline()
        .key('y', "yes")
        .key('n', "no")
        .default('n')
        .on_answer(move |answer, window, cx| {
            if answer != 'y' {
                WaitRegistry::end(key, ticket, cx);
                return;
            }
            if !WaitRegistry::owns(key, ticket, cx) {
                echo(window, cx, NOT_WAITED, MinibufferMessageKind::Message);
                return;
            }
            let Some(project) = project.upgrade() else {
                WaitRegistry::end(key, ticket, cx);
                return;
            };
            let reload = project.update(cx, |project, cx| {
                project.reload_buffers(HashSet::from_iter([buffer.clone()]), false, cx)
            });
            cx.spawn(async move |cx| {
                if let Err(error) = reload.await {
                    cx.update(|cx| WaitRegistry::end(key, ticket, cx));
                    echo_in(
                        handle,
                        format!("Could not discard changes to {name}: {error}"),
                        MinibufferMessageKind::Error,
                        cx,
                    );
                    return;
                }
                cx.update(|cx| release_and_close(buffer, ticket, WaitOutcome::Aborted, handle, cx));
            })
            .detach();
        })
        .on_cancel(move |_, cx| WaitRegistry::end(key, ticket, cx));
    bongos_minibuffer::read_key(workspace, prompt, window, cx);
}
