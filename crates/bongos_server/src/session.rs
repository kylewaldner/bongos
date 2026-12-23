//! The session: the state every window of the long-lived instance shares.
//!
//! While active it holds every buffer an editor tab in any window opened, so closing a tab or a
//! window never drops a buffer; a buffer leaves only through [`Session::kill`] or
//! [`Session::release`]. It also keeps the buffers in the order a focused window last showed
//! them, and the windows in the order they were last focused, which is where an open from the
//! command line goes. Activating it turns on project sharing ([`SessionProjects`]) and lends its
//! buffers to the workspace through [`workspace::SessionBuffers`].
//!
//! Every buffer it holds is handed to the [`RecoveryStore`], which keeps a recovery file while
//! the buffer has unsaved edits; a buffer that leaves the session loses its file.
//!
//! Turning it off is refused while a buffer it holds has unsaved edits; while off, nothing is
//! held and none of its observers act.
//!
//! A buffer killed through the live buffer registry (`buffer::KillBuffer`) leaves the session the
//! same way: the registry's buffer kinds hand it to [`workspace::forget_killed_session_buffer`],
//! which ends up in [`Session::kill_discarding`], so the session stops holding it, forgets when it
//! was shown and deletes its recovery file.

use std::rc::Rc;

use editor::Editor;
use gpui::{App, AppContext as _, Context, Entity, Global, WeakEntity, Window, WindowHandle};
use language::{Buffer, BufferId};
use settings::{Settings as _, SettingsStore};
use workspace::{
    MultiWorkspace, SessionBuffers, SessionProjects, UnsavedBuffers, Workspace, item::ItemHandle,
};

use crate::{RecoveryStore, ServerSettings};

pub struct Session {
    enabled: bool,
    /// Every buffer an editor tab opened, held until it is killed or released. One entry per
    /// buffer, however many tabs or windows show it.
    retained: Vec<Entity<Buffer>>,
    /// Buffer ids, the one a focused window showed last first.
    recency: Vec<BufferId>,
    /// The windows, the one focused last first.
    windows: Vec<WindowHandle<MultiWorkspace>>,
}

struct GlobalSession(Entity<Session>);

impl Global for GlobalSession {}

pub(crate) fn init(cx: &mut App) {
    let session = cx.new(|cx| {
        cx.observe_global::<SettingsStore>(Session::apply_settings)
            .detach();
        Session {
            enabled: false,
            retained: Vec::new(),
            recency: Vec::new(),
            windows: Vec::new(),
        }
    });
    cx.set_global(GlobalSession(session.clone()));

    let weak = session.downgrade();
    cx.observe_new(move |_: &mut Workspace, _, cx| {
        let Some(session) = weak.upgrade() else {
            return;
        };
        let workspace = cx.entity();
        session.update(cx, |_, cx| {
            cx.subscribe(&workspace, Session::workspace_event).detach();
        });
    })
    .detach();

    let weak = session.downgrade();
    cx.observe_new(move |_: &mut MultiWorkspace, window, cx| {
        let (Some(window), Some(session)) = (window, weak.upgrade()) else {
            return;
        };
        let Some(handle) = window.window_handle().downcast::<MultiWorkspace>() else {
            return;
        };
        session.update(cx, |session, cx| {
            if session.enabled && !session.windows.contains(&handle) {
                session.windows.push(handle);
            }
            cx.observe_window_activation(window, Session::window_activation_changed)
                .detach();
        });
    })
    .detach();

    session.update(cx, Session::apply_settings);
}

impl Session {
    /// The session, once [`crate::init`] has run.
    pub fn global(cx: &App) -> Option<Entity<Session>> {
        cx.try_global::<GlobalSession>()
            .map(|global| global.0.clone())
    }

    /// Whether the session is active.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// The buffers the session holds, in the order they were first opened.
    pub fn retained_buffers(&self) -> &[Entity<Buffer>] {
        &self.retained
    }

    /// Buffer ids, the one a focused window showed last first.
    pub fn recency(&self) -> &[BufferId] {
        &self.recency
    }

    /// The held buffers, the one a focused window showed last first; buffers never shown in a
    /// focused window follow, in the order they were opened.
    pub fn buffers_by_recency(&self, cx: &App) -> Vec<Entity<Buffer>> {
        let mut ordered = self
            .recency
            .iter()
            .filter_map(|id| {
                self.retained
                    .iter()
                    .find(|buffer| buffer.read(cx).remote_id() == *id)
                    .cloned()
            })
            .collect::<Vec<_>>();
        for buffer in &self.retained {
            if !ordered.contains(buffer) {
                ordered.push(buffer.clone());
            }
        }
        ordered
    }

    /// The open windows, the one focused last first: where an open from the command line goes.
    pub fn windows_by_recency(&self, cx: &App) -> Vec<WindowHandle<MultiWorkspace>> {
        let open = cx.windows();
        self.windows
            .iter()
            .filter(|handle| {
                open.iter()
                    .any(|window| window.window_id() == handle.window_id())
            })
            .copied()
            .collect()
    }

    /// Makes `window` the most recent window, as if it had just been focused.
    pub(crate) fn bring_to_front(
        &mut self,
        window: WindowHandle<MultiWorkspace>,
        cx: &mut Context<Self>,
    ) {
        if !self.enabled || self.windows.first() == Some(&window) {
            return;
        }
        self.windows.retain(|held| *held != window);
        self.windows.insert(0, window);
        cx.notify();
    }

    /// Every buffer with unsaved edits that the session holds, its own and the ones the shared
    /// projects keep for windows that closed.
    pub fn dirty_buffers(&self, cx: &App) -> Vec<Entity<Buffer>> {
        let mut dirty = self
            .retained
            .iter()
            .filter(|buffer| buffer.read(cx).is_dirty())
            .cloned()
            .collect::<Vec<_>>();
        for buffer in SessionProjects::dirty_kept_buffers(cx) {
            if !dirty.contains(&buffer) {
                dirty.push(buffer);
            }
        }
        dirty
    }

    /// Kills `buffer`: the session stops holding it and forgets when it was shown. Refused while
    /// the buffer has unsaved edits.
    pub fn kill(
        &mut self,
        buffer: &Entity<Buffer>,
        cx: &mut Context<Self>,
    ) -> Result<(), UnsavedBuffers> {
        self.release(buffer, cx)?;
        let id = buffer.read(cx).remote_id();
        self.recency.retain(|recent| *recent != id);
        Ok(())
    }

    /// Kills `buffer` whatever its edits: the user chose to discard them. The session stops
    /// holding it, forgets when it was shown and deletes its recovery file.
    pub fn kill_discarding(&mut self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
        self.discard(std::slice::from_ref(buffer), cx);
        let id = buffer.read(cx).remote_id();
        self.recency.retain(|recent| *recent != id);
    }

    /// Releases the hold a finished wait had on `buffer`: the session stops holding it. Refused
    /// while the buffer has unsaved edits.
    pub fn release(
        &mut self,
        buffer: &Entity<Buffer>,
        cx: &mut Context<Self>,
    ) -> Result<(), UnsavedBuffers> {
        if buffer.read(cx).is_dirty() {
            return Err(UnsavedBuffers(vec![buffer.clone()]));
        }
        self.retained.retain(|held| held != buffer);
        with_recovery(cx, |store, cx| store.remove(buffer, cx));
        cx.notify();
        Ok(())
    }

    /// Turns the session on or off. Turning it off is refused, with everything still held, while
    /// a buffer the session or a shared project holds has unsaved edits.
    pub fn set_enabled(
        &mut self,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), UnsavedBuffers> {
        if enabled == self.enabled {
            return Ok(());
        }
        if enabled {
            // Ahead of every buffer this run tracks, so none can overwrite a file a crashed run
            // left.
            with_recovery(cx, |store, _| store.set_aside_owned_leftovers());
            SessionProjects::set_enabled(true, cx)?;
            self.enabled = true;
            workspace::set_session_buffers(
                Some(Rc::new(Provider(cx.weak_entity())) as Rc<dyn SessionBuffers>),
                cx,
            );
            self.adopt_open_windows(cx);
        } else {
            let dirty = self
                .retained
                .iter()
                .filter(|buffer| buffer.read(cx).is_dirty())
                .cloned()
                .collect::<Vec<_>>();
            if !dirty.is_empty() {
                return Err(UnsavedBuffers(dirty));
            }
            SessionProjects::set_enabled(false, cx)?;
            self.enabled = false;
            self.retained.clear();
            with_recovery(cx, |store, _| store.remove_all());
            self.recency.clear();
            self.windows.clear();
            workspace::set_session_buffers(None, cx);
        }
        cx.notify();
        Ok(())
    }

    fn apply_settings(&mut self, cx: &mut Context<Self>) {
        let enabled = ServerSettings::get_global(cx).enabled;
        if let Err(unsaved) = self.set_enabled(enabled, cx) {
            log::warn!("the server stays on until they are saved or killed: {unsaved}");
        }
    }

    /// Takes in the windows and editor tabs that were open before the session turned on.
    fn adopt_open_windows(&mut self, cx: &mut Context<Self>) {
        let windows = cx.window_stack().unwrap_or_else(|| cx.windows());
        for window in windows {
            let Some(handle) = window.downcast::<MultiWorkspace>() else {
                continue;
            };
            if !self.windows.contains(&handle) {
                self.windows.push(handle);
            }
            let Ok(multi_workspace) = handle.read(cx) else {
                continue;
            };
            let buffers = multi_workspace
                .workspaces()
                .flat_map(|workspace| workspace.read(cx).items(cx).collect::<Vec<_>>())
                .filter_map(|item| editor_buffer(item.as_ref(), cx))
                .collect::<Vec<_>>();
            for buffer in buffers {
                self.retain(buffer, cx);
            }
        }
    }

    fn retain(&mut self, buffer: Entity<Buffer>, cx: &mut Context<Self>) {
        if !self.retained.contains(&buffer) {
            with_recovery(cx, |store, cx| store.track(&buffer, cx));
            self.retained.push(buffer);
        }
    }

    /// Moves `buffer` to the front of the recency order, holding it if it is not held yet.
    fn bump(&mut self, buffer: Entity<Buffer>, cx: &mut Context<Self>) {
        let id = buffer.read(cx).remote_id();
        self.retain(buffer, cx);
        if self.recency.first() == Some(&id) {
            return;
        }
        self.recency.retain(|recent| *recent != id);
        self.recency.insert(0, id);
        cx.notify();
    }

    /// Bumps the buffer of the active editor of `workspace`, if there is one.
    fn bump_active_item(&mut self, workspace: &Entity<Workspace>, cx: &mut Context<Self>) {
        let buffer = workspace
            .read(cx)
            .active_item(cx)
            .and_then(|item| editor_buffer(item.as_ref(), cx));
        if let Some(buffer) = buffer {
            self.bump(buffer, cx);
        }
    }

    fn workspace_event(
        &mut self,
        workspace: Entity<Workspace>,
        event: &workspace::Event,
        cx: &mut Context<Self>,
    ) {
        if !self.enabled {
            return;
        }
        match event {
            workspace::Event::ItemAdded { item } => {
                if let Some(buffer) = editor_buffer(item.as_ref(), cx) {
                    self.retain(buffer, cx);
                }
            }
            workspace::Event::ActiveItemChanged => {
                if is_shown_in_focused_window(&workspace, cx) {
                    self.bump_active_item(&workspace, cx);
                }
            }
            _ => {}
        }
    }

    fn window_activation_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled || !window.is_window_active() {
            return;
        }
        let Some(handle) = window.window_handle().downcast::<MultiWorkspace>() else {
            return;
        };
        if self.windows.first() != Some(&handle) {
            self.windows.retain(|window| *window != handle);
            self.windows.insert(0, handle);
            cx.notify();
        }
        let workspace = window
            .root::<MultiWorkspace>()
            .flatten()
            .map(|multi_workspace| multi_workspace.read(cx).workspace().clone());
        if let Some(workspace) = workspace {
            self.bump_active_item(&workspace, cx);
        }
    }

    /// Stops holding `buffers` without looking at their edits: the user chose to discard them.
    fn discard(&mut self, buffers: &[Entity<Buffer>], cx: &mut Context<Self>) {
        self.retained.retain(|held| !buffers.contains(held));
        with_recovery(cx, |store, cx| {
            for buffer in buffers {
                store.remove(buffer, cx);
            }
        });
        cx.notify();
    }
}

/// Runs `f` on the recovery store, when there is one.
fn with_recovery(cx: &mut App, f: impl FnOnce(&mut RecoveryStore, &mut Context<RecoveryStore>)) {
    if let Some(store) = RecoveryStore::global(cx) {
        store.update(cx, f);
    }
}

/// Whether `workspace` is the one the focused window shows.
fn is_shown_in_focused_window(workspace: &Entity<Workspace>, cx: &App) -> bool {
    cx.active_window()
        .and_then(|window| window.downcast::<MultiWorkspace>())
        .and_then(|window| window.read(cx).ok())
        .is_some_and(|multi_workspace| multi_workspace.workspace() == workspace)
}

/// The buffer an editor tab shows, when the item is an editor of one buffer.
pub(crate) fn editor_buffer(item: &dyn ItemHandle, cx: &App) -> Option<Entity<Buffer>> {
    item.act_as::<Editor>(cx)?
        .read(cx)
        .buffer()
        .read(cx)
        .as_singleton()
}

/// Whether the live buffer registry is installed.
fn live_registry_installed(cx: &App) -> bool {
    bongos_buffers_core::live::LiveBuffers::global(cx).is_some()
}

/// What the session lends the workspace crate.
struct Provider(WeakEntity<Session>);

impl SessionBuffers for Provider {
    fn buffers_by_recency(&self, cx: &App) -> Vec<Entity<Buffer>> {
        let Some(session) = self.0.upgrade() else {
            return Vec::new();
        };
        let held = session.read(cx).buffers_by_recency(cx);
        if !live_registry_installed(cx) {
            return held;
        }
        // The live registry's recency decides the order, so the switcher and the session agree;
        // a buffer that is no file or scratch buffer of the registry keeps its place after those
        // that are. No workspace, pane or editor is read: one may be mid-update, as a workspace
        // is while it serializes its editors, which asks for these buffers.
        let recency = bongos_buffers_core::live::ids_by_recency(cx);
        let mut ordered: Vec<(usize, Entity<Buffer>)> = Vec::new();
        let mut rest = Vec::new();
        for buffer in held {
            let position = bongos_buffers::kinds::registry_id_of(&buffer, cx)
                .and_then(|id| recency.iter().position(|recent| *recent == id));
            match position {
                Some(position) => ordered.push((position, buffer)),
                None => rest.push(buffer),
            }
        }
        ordered.sort_by_key(|(position, _)| *position);
        ordered
            .into_iter()
            .map(|(_, buffer)| buffer)
            .chain(rest)
            .collect()
    }

    fn discard(&self, buffers: &[Entity<Buffer>], cx: &mut App) {
        if let Some(session) = self.0.upgrade() {
            session.update(cx, |session, cx| session.discard(buffers, cx));
        }
    }

    fn forget_killed(&self, buffer: &Entity<Buffer>, cx: &mut App) {
        if let Some(session) = self.0.upgrade() {
            session.update(cx, |session, cx| session.kill_discarding(buffer, cx));
        }
    }
}
