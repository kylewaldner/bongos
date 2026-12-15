//! The scratch registry: every live scratch buffer by name, the editor that keeps it alive and
//! the window that editor was built in.
//!
//! The held editor of an entry is the only strong handle the registry keeps. It is bound to the
//! window it was built in (its focus and window subscriptions), so it only ever goes into a pane
//! of that window; any other window gets an editor of its own on the same buffer.

use std::collections::{BTreeMap, HashSet};

use bongos_buffers_model::names;
use editor::{Addon, Editor, UntitledOrigin};
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, EntityId, Global, KeyContext,
    Subscription, TaskExt as _, WeakEntity, Window,
};
use language::{Buffer, BufferEvent};
use project::Project;
use settings::{Settings as _, SettingsStore};
use workspace::{
    MinibufferMessageKind, MinibufferRouting, Pane, SaveIntent, Workspace, item::ItemHandle,
};

use crate::ScratchBuffersSettings;

/// The key context every scratch editor adds.
pub const KEY_CONTEXT: &str = "scratch_buffer";

/// Marks an editor as showing a scratch buffer, for the `scratch_buffer` key context.
pub struct ScratchAddon;

impl Addon for ScratchAddon {
    fn extend_key_context(&self, key_context: &mut KeyContext, _: &App) {
        key_context.add(KEY_CONTEXT);
    }

    fn to_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Who made a scratch buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The user, with a command or a new-file action.
    User,
    /// The interface, for its own output.
    Interface,
}

/// One live scratch buffer.
pub struct Scratch {
    pub buffer: Entity<Buffer>,
    /// The held editor: the strong handle that keeps the buffer alive while no pane shows it.
    pub editor: Entity<Editor>,
    /// The window the held editor was built in.
    pub window: AnyWindowHandle,
    pub project: WeakEntity<Project>,
    pub origin: Origin,
    /// Whether some pane has shown the buffer; only a shown buffer is dropped when closed.
    shown: bool,
    /// When the entry was made, relative to the others.
    created: u64,
    _buffer_events: Subscription,
}

struct TrackedWorkspace {
    workspace: WeakEntity<Workspace>,
    window: AnyWindowHandle,
    _events: Subscription,
    _release: Subscription,
}

/// The process-wide registry of scratch buffers.
pub struct ScratchBuffers {
    entries: BTreeMap<String, Scratch>,
    workspaces: Vec<TrackedWorkspace>,
    hook_installed: bool,
    next_created: u64,
}

struct GlobalScratchBuffers(Entity<ScratchBuffers>);

impl Global for GlobalScratchBuffers {}

/// What the echo area says when the project of a scratch buffer is gone.
pub fn project_closed_message(name: &str) -> String {
    format!("The project of {name} is closed")
}

/// Installs the registry, tracks every workspace and keeps the untitled hook in step with
/// `scratch_buffers.enabled`.
pub fn init(cx: &mut App) {
    let registry = cx.new(|_| ScratchBuffers {
        entries: BTreeMap::new(),
        workspaces: Vec::new(),
        hook_installed: false,
        next_created: 0,
    });
    cx.set_global(GlobalScratchBuffers(registry));
    cx.observe_new(
        |_: &mut Workspace, window: Option<&mut Window>, cx: &mut Context<Workspace>| {
            let Some(window) = window else {
                return;
            };
            let handle = window.window_handle();
            let workspace = cx.entity();
            if let Some(registry) = ScratchBuffers::global(cx) {
                registry.update(cx, |this, cx| this.track(workspace, handle, cx));
            }
        },
    )
    .detach();
    sync_hook(cx);
    cx.observe_global::<SettingsStore>(sync_hook).detach();
}

fn sync_hook(cx: &mut App) {
    let enabled = ScratchBuffersSettings::get_global(cx).enabled;
    let Some(registry) = ScratchBuffers::global(cx) else {
        return;
    };
    if registry.read(cx).hook_installed == enabled {
        return;
    }
    registry.update(cx, |this, _| this.hook_installed = enabled);
    if enabled {
        editor::set_untitled_hook(cx, adopt_untitled);
    } else {
        editor::clear_untitled_hook(cx);
    }
}

/// Turns an untitled editor into a scratch buffer. A new one takes the next free numbered name;
/// a restored one takes `*scratch*` when free and starts empty.
fn adopt_untitled(
    editor: &Entity<Editor>,
    origin: UntitledOrigin,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(registry) = ScratchBuffers::global(cx) else {
        return;
    };
    let (buffer, project) = {
        let editor = editor.read(cx);
        (
            editor.buffer().read(cx).as_singleton(),
            editor.project().cloned(),
        )
    };
    let (Some(buffer), Some(project)) = (buffer, project) else {
        return;
    };
    if project.read(cx).is_remote() {
        return;
    }
    let name = {
        let this = registry.read(cx);
        match origin {
            UntitledOrigin::Restored if !this.entries.contains_key(names::DEFAULT) => {
                names::DEFAULT.to_string()
            }
            _ => names::next_free(&this.taken()),
        }
    };
    if origin == UntitledOrigin::Restored {
        buffer.update(cx, |buffer, cx| {
            if buffer.len() > 0 {
                buffer.set_text("", cx);
                if let Some(entry) = buffer.peek_undo_stack() {
                    buffer.forget_transaction(entry.transaction_id());
                }
            }
        });
    }
    adopt(
        &registry,
        name,
        buffer,
        editor.clone(),
        &project,
        Origin::User,
        // A new-file editor is already in a pane; a restored one is added after the hook.
        origin == UntitledOrigin::New,
        window,
        cx,
    );
}

#[allow(clippy::too_many_arguments)]
fn adopt(
    registry: &Entity<ScratchBuffers>,
    name: String,
    buffer: Entity<Buffer>,
    editor: Entity<Editor>,
    project: &Entity<Project>,
    origin: Origin,
    shown: bool,
    window: &Window,
    cx: &mut App,
) {
    buffer.update(cx, |buffer, cx| buffer.set_discardable(true, cx));
    project.update(cx, |project, cx| project.set_fundamental(&buffer, true, cx));
    decorate(&editor, &name, cx);
    let entry_window = window.window_handle();
    let project = project.downgrade();
    let mirrored_name = name.clone();
    let mirrored_project = project.clone();
    let buffer_id = buffer.entity_id();
    registry.update(cx, |this, cx| {
        let buffer_events = watch_buffer(&buffer, cx);
        let created = this.next_created;
        this.next_created += 1;
        this.entries.insert(
            name,
            Scratch {
                buffer,
                editor,
                window: entry_window,
                project,
                origin,
                shown,
                created,
                _buffer_events: buffer_events,
            },
        );
    });
    crate::kinds::scratch::mirror(
        &mirrored_name,
        buffer_id,
        mirrored_project,
        Some(window),
        cx,
    );
}

/// Turns the scratch buffer `buffer` into a file buffer once it gains a file.
fn watch_buffer(buffer: &Entity<Buffer>, cx: &mut Context<ScratchBuffers>) -> Subscription {
    cx.subscribe(buffer, |this, buffer, event, cx| {
        if matches!(event, BufferEvent::FileHandleChanged) && buffer.read(cx).file().is_some() {
            this.became_file(&buffer, cx);
        }
    })
}

/// Adds the scratch addon to `editor` and titles its buffer `name`.
pub(crate) fn decorate(editor: &Entity<Editor>, name: &str, cx: &mut App) {
    editor.update(cx, |editor, cx| {
        editor.register_addon(ScratchAddon);
        editor.buffer().update(cx, |multibuffer, cx| {
            multibuffer.set_title(name.to_string(), cx)
        });
    });
}

/// The editor `item` is, when it shows the buffer `buffer_id`.
fn editor_of(item: &dyn ItemHandle, buffer_id: EntityId, cx: &App) -> Option<Entity<Editor>> {
    let editor = item.downcast::<Editor>()?;
    let shows = editor
        .read(cx)
        .buffer()
        .read(cx)
        .as_singleton()
        .is_some_and(|buffer| buffer.entity_id() == buffer_id);
    shows.then_some(editor)
}

impl ScratchBuffers {
    /// The registry, once [`init`] ran.
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalScratchBuffers>()
            .map(|global| global.0.clone())
    }

    /// The entry named `name`.
    pub fn get(&self, name: &str) -> Option<&Scratch> {
        self.entries.get(name)
    }

    /// The names of every live scratch buffer, in order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }

    /// The name of the scratch buffer `buffer`.
    pub fn name_of(&self, buffer: &Entity<Buffer>) -> Option<&str> {
        self.entries
            .iter()
            .find(|(_, entry)| entry.buffer == *buffer)
            .map(|(name, _)| name.as_str())
    }

    /// Every live scratch buffer with its name, oldest first.
    pub fn in_creation_order(&self) -> Vec<(&str, &Scratch)> {
        let mut entries = self
            .entries
            .iter()
            .map(|(name, entry)| (name.as_str(), entry))
            .collect::<Vec<_>>();
        entries.sort_by_key(|(_, entry)| entry.created);
        entries
    }

    fn taken(&self) -> Vec<&str> {
        self.names().collect()
    }

    fn track(
        &mut self,
        workspace: Entity<Workspace>,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        self.workspaces
            .retain(|tracked| tracked.workspace.upgrade().is_some());
        let events = cx.subscribe(&workspace, |this, _, event, cx| match event {
            workspace::Event::ItemAdded { item } => this.mark_shown(item.as_ref(), cx),
            workspace::Event::ItemRemoved { .. } => this.drop_closed_empty(cx),
            _ => {}
        });
        let released_id = workspace.entity_id();
        let release = cx.observe_release(&workspace, move |this, released, cx| {
            this.workspace_released(released_id, released.project().entity_id(), cx)
        });
        self.workspaces.push(TrackedWorkspace {
            workspace: workspace.downgrade(),
            window,
            _events: events,
            _release: release,
        });
    }

    /// Drops the entries of a closed workspace's project. Scratch text is session-local and the
    /// held editor is bound to its window, so the entry cannot outlive the window; the held editor
    /// also holds the project strongly and would keep it alive. An entry stays while another
    /// tracked workspace uses the same project. An entry that a pane of another workspace still
    /// shows stays too, re-homed on the editor of that pane, so the old held editor is freed.
    fn workspace_released(
        &mut self,
        workspace_id: EntityId,
        project_id: EntityId,
        cx: &mut Context<Self>,
    ) {
        self.workspaces
            .retain(|tracked| tracked.workspace.entity_id() != workspace_id);
        let in_use = self.workspaces.iter().any(|tracked| {
            tracked
                .workspace
                .upgrade()
                .is_some_and(|workspace| workspace.read(cx).project().entity_id() == project_id)
        });
        if in_use {
            return;
        }
        let mut shown_elsewhere = Vec::new();
        for (name, entry) in &self.entries {
            if entry.project.entity_id() != project_id {
                continue;
            }
            let buffer_id = entry.buffer.entity_id();
            let found = self.workspaces.iter().find_map(|tracked| {
                let workspace = tracked.workspace.upgrade()?;
                let workspace = workspace.read(cx);
                workspace.panes().iter().find_map(|pane| {
                    pane.read(cx)
                        .items()
                        .find_map(|item| editor_of(item.as_ref(), buffer_id, cx))
                        .map(|editor| (editor, tracked.window))
                })
            });
            if let Some((editor, window)) = found {
                shown_elsewhere.push((name.clone(), editor, window));
            }
        }
        let mut kept = HashSet::new();
        for (name, editor, window) in shown_elsewhere {
            let project = editor.read(cx).project().map(|project| project.downgrade());
            if let Some(entry) = self.entries.get_mut(&name) {
                entry.editor = editor;
                entry.window = window;
                if let Some(project) = project {
                    entry.project = project;
                }
            }
            kept.insert(name);
        }
        let mut gone = Vec::new();
        self.entries.retain(|name, entry| {
            let keep = entry.project.entity_id() != project_id || kept.contains(name);
            if !keep {
                gone.push(name.clone());
            }
            keep
        });
        for name in gone {
            crate::kinds::scratch::forget_later(&name, cx);
        }
    }

    fn mark_shown(&mut self, item: &dyn ItemHandle, cx: &App) {
        for entry in self.entries.values_mut() {
            if editor_of(item, entry.buffer.entity_id(), cx).is_some() {
                entry.shown = true;
            }
        }
    }

    /// Every center pane of every workspace. `current` stands in for its own entity, which may be
    /// borrowed by the caller.
    fn all_panes(&self, current: Option<&Workspace>, cx: &App) -> Vec<Entity<Pane>> {
        let current_id = current.map(|workspace| workspace.weak_handle().entity_id());
        let mut panes = current
            .map(|workspace| workspace.panes().to_vec())
            .unwrap_or_default();
        for tracked in &self.workspaces {
            if Some(tracked.workspace.entity_id()) == current_id {
                continue;
            }
            if let Some(workspace) = tracked.workspace.upgrade() {
                panes.extend(workspace.read(cx).panes().iter().cloned());
            }
        }
        panes
    }

    /// Whether any pane holds the item `item_id`.
    fn shows_item(&self, item_id: EntityId, current: Option<&Workspace>, cx: &App) -> bool {
        self.all_panes(current, cx)
            .iter()
            .any(|pane| pane.read(cx).items().any(|item| item.item_id() == item_id))
    }

    /// Drops every shown, empty scratch buffer that no pane holds an editor of.
    fn drop_closed_empty(&mut self, cx: &mut Context<Self>) {
        // While buffers are on, closing a tab hides the buffer; only a kill drops it.
        if bongos_buffers_core::live::enabled(cx) {
            return;
        }
        let panes = self.all_panes(None, cx);
        let mut held = HashSet::new();
        for pane in &panes {
            for item in pane.read(cx).items() {
                for entry in self.entries.values() {
                    let buffer_id = entry.buffer.entity_id();
                    if editor_of(item.as_ref(), buffer_id, cx).is_some() {
                        held.insert(buffer_id);
                    }
                }
            }
        }
        let mut dropped = Vec::new();
        self.entries.retain(|name, entry| {
            let keep = !entry.shown
                || held.contains(&entry.buffer.entity_id())
                || entry.buffer.read(cx).len() > 0;
            if !keep {
                dropped.push(name.clone());
            }
            keep
        });
        // Text queued for a closed buffer is dropped, as for a killed one.
        for name in dropped {
            crate::append::fail_killed(&name, cx);
            crate::kinds::scratch::forget_later(&name, cx);
        }
    }

    /// Turns the scratch buffer `buffer`, which now has a file, into a file buffer: it is no
    /// longer discardable nor in fundamental mode (so its language follows the file), every
    /// editor of it drops the scratch addon and its title, and the entry is dropped, which frees
    /// the name.
    fn became_file(&mut self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
        let buffer_id = buffer.entity_id();
        let Some(name) = self
            .entries
            .iter()
            .find(|(_, entry)| entry.buffer.entity_id() == buffer_id)
            .map(|(name, _)| name.clone())
        else {
            return;
        };
        let Some(entry) = self.entries.remove(&name) else {
            return;
        };
        // Text still queued for the name never goes into the file, nor into a new buffer.
        crate::append::fail_killed(&name, cx);
        crate::kinds::scratch::forget_later(&name, cx);
        buffer.update(cx, |buffer, cx| buffer.set_discardable(false, cx));
        if let Some(project) = entry.project.upgrade() {
            project.update(cx, |project, cx| project.set_fundamental(buffer, false, cx));
        }
        let mut editors = vec![entry.editor];
        for pane in self.all_panes(None, cx) {
            for item in pane.read(cx).items() {
                if let Some(editor) = editor_of(item.as_ref(), buffer_id, cx)
                    && !editors.contains(&editor)
                {
                    editors.push(editor);
                }
            }
        }
        for editor in editors {
            editor.update(cx, |editor, cx| {
                editor.unregister_addon::<ScratchAddon>();
                editor
                    .buffer()
                    .update(cx, |multibuffer, cx| multibuffer.clear_title(cx));
                cx.notify();
            });
        }
    }

    /// The window of the tracked workspace `workspace_id`.
    pub(crate) fn window_of(&self, workspace_id: EntityId) -> Option<AnyWindowHandle> {
        self.workspaces
            .iter()
            .find(|tracked| tracked.workspace.entity_id() == workspace_id)
            .map(|tracked| tracked.window)
    }

    /// The windows of the tracked workspaces whose project is `project_id`.
    pub(crate) fn project_windows(&self, project_id: EntityId, cx: &App) -> Vec<AnyWindowHandle> {
        self.workspaces
            .iter()
            .filter(|tracked| {
                tracked
                    .workspace
                    .upgrade()
                    .is_some_and(|workspace| workspace.read(cx).project().entity_id() == project_id)
            })
            .map(|tracked| tracked.window)
            .collect()
    }

    /// Every editor of the buffer `buffer_id` in a center pane of a tracked workspace, with its
    /// pane and that pane's window.
    pub(crate) fn pane_editors(
        &self,
        buffer_id: EntityId,
        cx: &App,
    ) -> Vec<(Entity<Pane>, AnyWindowHandle, Entity<Editor>)> {
        let mut found = Vec::new();
        for tracked in &self.workspaces {
            let Some(workspace) = tracked.workspace.upgrade() else {
                continue;
            };
            for pane in workspace.read(cx).panes() {
                for item in pane.read(cx).items() {
                    if let Some(editor) = editor_of(item.as_ref(), buffer_id, cx) {
                        found.push((pane.clone(), tracked.window, editor));
                    }
                }
            }
        }
        found
    }

    /// Every editor of the buffer `buffer_id` in a center pane of a tracked workspace, with its
    /// workspace, pane and that pane's window.
    pub(crate) fn pane_views(
        &self,
        buffer_id: EntityId,
        cx: &App,
    ) -> Vec<(
        Entity<Workspace>,
        Entity<Pane>,
        AnyWindowHandle,
        Entity<Editor>,
    )> {
        let mut found = Vec::new();
        for tracked in &self.workspaces {
            let Some(workspace) = tracked.workspace.upgrade() else {
                continue;
            };
            for pane in workspace.read(cx).panes() {
                for item in pane.read(cx).items() {
                    if let Some(editor) = editor_of(item.as_ref(), buffer_id, cx) {
                        found.push((workspace.clone(), pane.clone(), tracked.window, editor));
                    }
                }
            }
        }
        found
    }

    /// Every editor of the scratch buffer `name`: the held editor and every editor in a pane,
    /// each once.
    pub(crate) fn editors(&self, name: &str, cx: &App) -> Vec<Entity<Editor>> {
        let Some(entry) = self.entries.get(name) else {
            return Vec::new();
        };
        let mut editors = vec![entry.editor.clone()];
        for (_, _, editor) in self.pane_editors(entry.buffer.entity_id(), cx) {
            if !editors.contains(&editor) {
                editors.push(editor);
            }
        }
        editors
    }

    /// Points the entry `name` at a new buffer and held editor, as when an appended buffer is
    /// rebuilt after a trim. The old buffer and held editor are released.
    pub(crate) fn replace_buffer(
        &mut self,
        name: &str,
        buffer: Entity<Buffer>,
        editor: Entity<Editor>,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.entries.get_mut(name) else {
            return;
        };
        entry._buffer_events = watch_buffer(&buffer, cx);
        entry.buffer = buffer;
        entry.editor = editor;
        entry.window = window;
    }

    fn remove_buffer(&mut self, buffer_id: EntityId) {
        self.entries
            .retain(|_, entry| entry.buffer.entity_id() != buffer_id);
    }

    /// Creates the scratch buffer `name` in `workspace`'s project: an empty, discardable plain
    /// text buffer in fundamental mode and a held editor built in `window`. Returns the held
    /// editor; when `name` is taken, returns that entry's editor and creates nothing. Returns
    /// `None` without the registry or on a remote project.
    pub fn create(
        workspace: &Workspace,
        name: &str,
        origin: Origin,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<Editor>> {
        let registry = Self::global(cx)?;
        if let Some(entry) = registry.read(cx).entries.get(name) {
            return Some(entry.editor.clone());
        }
        let project = workspace.project().clone();
        if project.read(cx).is_remote() {
            return None;
        }
        let buffer = project.update(cx, |project, cx| {
            project.create_local_buffer("", Some(language::PLAIN_TEXT.clone()), false, cx)
        });
        let editor =
            cx.new(|cx| Editor::for_buffer(buffer.clone(), Some(project.clone()), window, cx));
        adopt(
            &registry,
            name.to_string(),
            buffer,
            editor.clone(),
            &project,
            origin,
            false,
            window,
            cx,
        );
        Some(editor)
    }

    /// Shows the scratch buffer `name` in `pane` and returns the editor that shows it there. An
    /// editor of the buffer already in `pane` is activated. Otherwise, in the window the held
    /// editor was built in, the held editor goes in when no pane holds it, and a clone of it when
    /// one does; any other window gets a new editor of the same buffer. When the project is gone
    /// it echoes and changes nothing.
    pub fn reveal(
        name: &str,
        workspace: &mut Workspace,
        pane: &Entity<Pane>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Option<Entity<Editor>> {
        let registry = Self::global(cx)?;
        let (buffer, held, home, project) = {
            let entry = registry.read(cx).entries.get(name)?;
            (
                entry.buffer.clone(),
                entry.editor.clone(),
                entry.window,
                entry.project.clone(),
            )
        };
        let Some(project) = project.upgrade() else {
            MinibufferRouting::message(
                window,
                cx,
                &project_closed_message(name),
                MinibufferMessageKind::Message,
            );
            return None;
        };
        let buffer_id = buffer.entity_id();
        let existing =
            pane.read(cx).items().enumerate().find_map(|(index, item)| {
                editor_of(item.as_ref(), buffer_id, cx).map(|e| (index, e))
            });
        if let Some((index, editor)) = existing {
            pane.update(cx, |pane, cx| {
                pane.activate_item(index, true, true, window, cx)
            });
            return Some(editor);
        }
        let editor = if window.window_handle() != home {
            let editor = cx.new(|cx| Editor::for_buffer(buffer, Some(project), window, cx));
            decorate(&editor, name, cx);
            editor
        } else if registry
            .read(cx)
            .shows_item(held.entity_id(), Some(workspace), cx)
        {
            // The clone shares the held editor's multibuffer, and so its title.
            let editor = held.update(cx, |held, cx| cx.new(|cx| held.clone(window, cx)));
            editor.update(cx, |editor, _| editor.register_addon(ScratchAddon));
            editor
        } else {
            held
        };
        workspace.add_item(
            pane.clone(),
            Box::new(editor.clone()),
            None,
            true,
            true,
            window,
            cx,
        );
        registry.update(cx, |this, _| {
            if let Some(entry) = this.entries.get_mut(name) {
                entry.shown = true;
            }
        });
        Some(editor)
    }

    /// A new view of the scratch buffer `name` for a pane of `workspace`: the held editor when
    /// this is its window and no pane holds it, else a new editor of the same buffer.
    pub(crate) fn view_for(
        name: &str,
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<Editor>> {
        let registry = Self::global(cx)?;
        let (buffer, held, home, project) = {
            let entry = registry.read(cx).entries.get(name)?;
            (
                entry.buffer.clone(),
                entry.editor.clone(),
                entry.window,
                entry.project.upgrade()?,
            )
        };
        let held_shown =
            registry
                .read(cx)
                .shows_item(held.entity_id(), Some(workspace.read(cx)), cx);
        let editor = if window.window_handle() == home && !held_shown {
            held
        } else {
            let editor = cx.new(|cx| Editor::for_buffer(buffer, Some(project), window, cx));
            decorate(&editor, name, cx);
            editor
        };
        registry.update(cx, |this, _| {
            if let Some(entry) = this.entries.get_mut(name) {
                entry.shown = true;
            }
        });
        Some(editor)
    }

    /// Drops the scratch buffer `name` and closes every editor of it in every workspace without
    /// saving. The closing runs once the current update ends, so a workspace action may call
    /// this. Returns whether `name` existed.
    pub fn kill(name: &str, cx: &mut App) -> bool {
        let Some(registry) = Self::global(cx) else {
            return false;
        };
        let Some(entry) = registry.update(cx, |this, _| this.entries.remove(name)) else {
            return false;
        };
        crate::append::fail_killed(name, cx);
        crate::kinds::scratch::forget(name, cx);
        let buffer_id = entry.buffer.entity_id();
        drop(entry);
        let workspaces = registry
            .read(cx)
            .workspaces
            .iter()
            .map(|tracked| (tracked.workspace.clone(), tracked.window))
            .collect::<Vec<_>>();
        cx.defer(move |cx| {
            for (workspace, window) in workspaces {
                let Some(workspace) = workspace.upgrade() else {
                    continue;
                };
                window
                    .update(cx, |_, window, cx| {
                        let panes = workspace.read(cx).panes().to_vec();
                        for pane in panes {
                            pane.update(cx, |pane, cx| {
                                let ids = pane
                                    .items()
                                    .filter_map(|item| editor_of(item.as_ref(), buffer_id, cx))
                                    .map(|editor| editor.entity_id())
                                    .collect::<Vec<_>>();
                                if !ids.is_empty() {
                                    pane.close_items(window, cx, SaveIntent::Skip, &|id| {
                                        ids.contains(&id)
                                    })
                                    .detach_and_log_err(cx);
                                }
                            });
                        }
                    })
                    .ok();
            }
        });
        true
    }

    /// Drops the entry of `buffer`, which was killed elsewhere, and frees its name. Text still
    /// queued for it is dropped and its callers fail.
    pub fn on_killed(buffer: &Entity<Buffer>, cx: &mut App) {
        if let Some(registry) = Self::global(cx) {
            let name = registry.read(cx).name_of(buffer).map(str::to_string);
            let buffer_id = buffer.entity_id();
            registry.update(cx, |this, _| this.remove_buffer(buffer_id));
            if let Some(name) = name {
                crate::append::fail_killed(&name, cx);
                crate::kinds::scratch::forget(&name, cx);
            }
        }
    }
}

#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;
