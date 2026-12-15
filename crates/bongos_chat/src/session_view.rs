//! The session view of the Chats panel (design D14, D20): a one-line header above a [`PaneGroup`]
//! with the chat's terminal and, in dual layout, the prompts pane split to the right.
//!
//! The terminal pane holds a `TerminalView` on the terminal the runtime owns; the view never
//! starts or stops anything. The prompts pane holds an editor on the chat's prompts file, built by
//! the global [`PromptPaneProvider`] (a plain editor until feature 25 plugs in). Hiding the prompts
//! pane only takes it out of the group: the pane and its editor stay alive in this view, so unsaved
//! text survives, and the terminal is not touched. The shown layout is written to the chat's
//! record and read back when the view is created. Focus never moves to the terminal on its own.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, atomic::AtomicUsize};

use bongos_chat_model::{ChatRecord, Layout};
use collections::HashMap;
use editor::Editor;
use fs::{CreateOptions, Fs};
use gpui::{
    Action as _, AnyElement, AnyWindowHandle, App, AppContext as _, Context, ElementId, Entity,
    EventEmitter, FocusHandle, Focusable, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Subscription, Task, WeakEntity, Window,
};
use language::{Buffer, BufferEvent};
use project::Project;
use settings::{Settings as _, SettingsStore};
use terminal_view::TerminalView;
use ui::{Button, Clickable as _, Color, Label, LabelCommon as _, LabelSize, h_flex, v_flex};
use workspace::item::ItemHandle;
use workspace::{Pane, PaneGroup, PaneRenderContext, SplitDirection, Workspace};

use crate::layout::{self, PROMPT_PANE_OFF};
use crate::list_view::{ESTIMATED_SUFFIX, estimated_tag};
use crate::send::prompts_file;
use crate::{ChannelStatus, ChatRuntime, ChatRuntimeEvent, ChatStoreEvent, ChatsSettings};

/// Builds the item of the prompts pane for a prompts file. The default is a plain editor; feature
/// 25 installs its own with [`set_prompt_pane_provider`]. The item must act as an [`Editor`] for
/// `chat: send region` to read its text.
pub trait PromptPaneProvider: 'static {
    fn build_item(
        &self,
        buffer: Entity<Buffer>,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut App,
    ) -> Box<dyn ItemHandle>;

    /// Extra text for the session header about `item`, the item of the prompts pane (for
    /// feature 25, the mode line). Asked on every render; the view re-renders when the prompts
    /// editor changes, so it can follow point.
    fn mode_line(&self, _item: &dyn ItemHandle, _cx: &App) -> Option<SharedString> {
        None
    }
}

/// A plain text editor: no block rules, no `prompts:` commands.
struct PlainEditor;

impl PromptPaneProvider for PlainEditor {
    fn build_item(
        &self,
        buffer: Entity<Buffer>,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut App,
    ) -> Box<dyn ItemHandle> {
        Box::new(cx.new(|cx| Editor::for_buffer(buffer, Some(project), window, cx)))
    }
}

struct GlobalPromptPaneProvider(Rc<dyn PromptPaneProvider>);

impl gpui::Global for GlobalPromptPaneProvider {}

/// Replaces the default plain-editor provider of the prompts pane.
pub fn set_prompt_pane_provider(provider: impl PromptPaneProvider, cx: &mut App) {
    cx.set_global(GlobalPromptPaneProvider(Rc::new(provider)));
}

pub(crate) fn prompt_pane_provider(cx: &App) -> Rc<dyn PromptPaneProvider> {
    cx.try_global::<GlobalPromptPaneProvider>()
        .map(|global| global.0.clone())
        .unwrap_or_else(|| Rc::new(PlainEditor))
}

/// The text a window shows in place of a chat that another window shows.
pub const SHOWN_ELSEWHERE: &str = "Shown in another window";

/// Which window shows each chat while sessions share their projects: a chat shows in one window at
/// a time, so its terminal has one view and one input path. Chats keep running without windows
/// (the runtime owns the terminals), so a claim only says where the chat is shown. While project
/// sharing is off, nothing is claimed and every Chats panel shows its own view.
#[derive(Default)]
pub struct ChatViews {
    claims: collections::HashMap<String, (WeakEntity<SessionView>, AnyWindowHandle)>,
}

impl gpui::Global for ChatViews {}

impl ChatViews {
    /// Whether windows share chats at all.
    fn active(cx: &App) -> bool {
        workspace::SessionProjects::enabled(cx)
    }

    /// The session view that shows `chat_id` now, if one does: its window is still open.
    pub fn holder(chat_id: &str, cx: &App) -> Option<Entity<SessionView>> {
        let (view, window) = cx.try_global::<Self>()?.claims.get(chat_id)?;
        if !cx.windows().contains(window) {
            return None;
        }
        view.upgrade()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionViewEvent {
    /// The "Chats" link of the header was clicked.
    ShowList,
}

/// One chat's terminal and prompts panes.
pub struct SessionView {
    self_id: gpui::EntityId,
    chat_id: String,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    fs: Arc<dyn Fs>,
    focus_handle: FocusHandle,
    terminal_pane: Entity<Pane>,
    prompts_pane: Entity<Pane>,
    group: PaneGroup,
    active_pane: Entity<Pane>,
    /// The layout the record asks for; what is shown also depends on `chats.prompt_pane`.
    layout: Layout,
    terminal_view: Option<Entity<TerminalView>>,
    /// The prompts file the prompts pane shows.
    loaded_prompts: Option<PathBuf>,
    /// The prompts file being opened, while it is.
    loading_prompts: Option<PathBuf>,
    _loading_prompts: Option<Task<()>>,
    /// Re-renders the header when the prompts editor changes.
    _prompts_observation: Vec<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SessionViewEvent> for SessionView {}

impl Focusable for SessionView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

fn new_pane(
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    pane_history_timestamp: Arc<AtomicUsize>,
    window: &mut Window,
    cx: &mut Context<SessionView>,
) -> Entity<Pane> {
    cx.new(|cx| {
        let mut pane = Pane::new(
            workspace,
            project,
            pane_history_timestamp,
            None,
            gpui::NoAction.boxed_clone(),
            false,
            window,
            cx,
        );
        pane.set_can_navigate(false, cx);
        pane.set_close_pane_if_empty(false, cx);
        pane.set_should_display_tab_bar(|_, _| false);
        pane.display_nav_history_buttons(None);
        pane
    })
}

impl SessionView {
    pub fn new(
        chat_id: String,
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        fs: Arc<dyn Fs>,
        pane_history_timestamp: Arc<AtomicUsize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let layout = ChatRuntime::global(cx)
            .and_then(|runtime| {
                let store = runtime.read(cx).store().read(cx);
                Some(store.find(&chat_id)?.entry.record()?.layout)
            })
            .unwrap_or_default();
        let terminal_pane = new_pane(
            workspace.clone(),
            project.clone(),
            pane_history_timestamp.clone(),
            window,
            cx,
        );
        let prompts_pane = new_pane(
            workspace.clone(),
            project.clone(),
            pane_history_timestamp,
            window,
            cx,
        );
        let mut subscriptions = Vec::new();
        for pane in [&terminal_pane, &prompts_pane] {
            subscriptions.push(cx.subscribe_in(
                pane,
                window,
                |this, pane, event: &workspace::pane::Event, _, cx| {
                    if matches!(event, workspace::pane::Event::Focus) {
                        this.active_pane = pane.clone();
                        cx.notify();
                    }
                },
            ));
        }
        if let Some(runtime) = ChatRuntime::global(cx) {
            subscriptions.push(cx.subscribe_in(
                &runtime,
                window,
                |this, _, event: &ChatRuntimeEvent, window, cx| {
                    let ChatRuntimeEvent::Changed(id) = event;
                    if *id == this.chat_id {
                        this.sync_terminal(window, cx);
                    }
                    cx.notify();
                },
            ));
            let store = runtime.read(cx).store().clone();
            subscriptions.push(cx.observe(&store, |_, _, cx| cx.notify()));
            subscriptions.push(cx.subscribe_in(
                &store,
                window,
                |this, _, event: &ChatStoreEvent, window, cx| {
                    let ChatStoreEvent::Changed = event;
                    this.follow_prompts_file(window, cx);
                },
            ));
        }
        subscriptions.push(
            cx.observe_global_in::<SettingsStore>(window, |this, window, cx| {
                this.apply_layout(window, cx);
            }),
        );
        let released_id = chat_id.clone();
        subscriptions.push(cx.on_release(move |this, cx| {
            // The claim of a view that goes away (its window or panel closed) is let go.
            if let Some(views) = cx.try_global::<ChatViews>()
                && views
                    .claims
                    .get(&released_id)
                    .is_some_and(|(held, _)| held.entity_id() == this.self_id)
            {
                cx.global_mut::<ChatViews>().claims.remove(&released_id);
            }
        }));
        let mut this = Self {
            self_id: cx.entity_id(),
            chat_id,
            workspace,
            project,
            fs,
            focus_handle: cx.focus_handle(),
            group: PaneGroup::new(terminal_pane.clone()),
            active_pane: terminal_pane.clone(),
            terminal_pane,
            prompts_pane,
            layout,
            terminal_view: None,
            loaded_prompts: None,
            loading_prompts: None,
            _loading_prompts: None,
            _prompts_observation: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.rebuild_group(cx);
        this.sync_terminal(window, cx);
        this.load_prompts(window, cx);
        this
    }

    pub fn chat_id(&self) -> &str {
        &self.chat_id
    }

    pub fn terminal_pane(&self) -> &Entity<Pane> {
        &self.terminal_pane
    }

    pub fn prompts_pane(&self) -> &Entity<Pane> {
        &self.prompts_pane
    }

    /// The terminal view, once the chat has a terminal.
    pub fn terminal_view(&self) -> Option<&Entity<TerminalView>> {
        self.terminal_view.as_ref()
    }

    /// The layout shown: the record's, unless `chats.prompt_pane` is false.
    pub fn shown_layout(&self, cx: &App) -> Layout {
        layout::effective(self.layout, ChatsSettings::get_global(cx).prompt_pane)
    }

    /// The panes in the group now: the terminal pane, and the prompts pane in dual layout.
    pub fn visible_panes(&self) -> Vec<Entity<Pane>> {
        self.group.panes().into_iter().cloned().collect()
    }

    /// The editor of the prompts pane, once its buffer has loaded.
    pub fn prompts_editor(&self, cx: &App) -> Option<Entity<Editor>> {
        self.prompts_pane
            .read(cx)
            .active_item()?
            .act_as::<Editor>(cx)
    }

    /// The prompts file the prompts pane shows, once it has loaded.
    pub fn prompts_file(&self) -> Option<&Path> {
        self.loaded_prompts.as_deref()
    }

    /// The prompts editor while keyboard focus is inside the prompts pane.
    pub fn focused_prompts_editor(&self, window: &Window, cx: &App) -> Option<Entity<Editor>> {
        if !self
            .prompts_pane
            .focus_handle(cx)
            .contains_focused(window, cx)
        {
            return None;
        }
        self.prompts_editor(cx)
    }

    /// The path of the record file of this chat.
    fn record_path(&self, cx: &App) -> Option<PathBuf> {
        let store = ChatRuntime::global(cx)?.read(cx).store().clone();
        store
            .read(cx)
            .index()
            .iter()
            .find(|(_, chat)| chat.entry.id() == self.chat_id)
            .map(|(path, _)| path.clone())
    }

    /// Puts the terminal pane and the prompts pane in the group the layout asks for.
    fn rebuild_group(&mut self, cx: &mut Context<Self>) {
        let mut group = PaneGroup::new(self.terminal_pane.clone());
        if layout::shows_prompts(self.shown_layout(cx)) {
            group.split(
                &self.terminal_pane,
                &self.prompts_pane,
                SplitDirection::Right,
                cx,
            );
        }
        self.group = group;
        if !self.group.panes().contains(&&self.active_pane) {
            self.active_pane = self.terminal_pane.clone();
        }
        cx.notify();
    }

    /// Follows a change of `chats.prompt_pane`. Focus inside a pane that goes away moves to the
    /// view itself, never to the terminal.
    fn apply_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_prompts = self.visible_panes().contains(&self.prompts_pane);
        let had_focus = self
            .prompts_pane
            .focus_handle(cx)
            .contains_focused(window, cx);
        self.rebuild_group(cx);
        let has_prompts = self.visible_panes().contains(&self.prompts_pane);
        if had_prompts && !has_prompts && had_focus {
            window.focus(&self.focus_handle, cx);
        }
    }

    /// `chat: toggle prompt editor`: removes the prompts pane, or adds it back, and writes the
    /// choice to the record. Refused with the text to show while `chats.prompt_pane` is false.
    pub fn toggle_prompt_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if !ChatsSettings::get_global(cx).prompt_pane {
            return Err(PROMPT_PANE_OFF);
        }
        let showing = !layout::shows_prompts(self.layout);
        self.set_layout(layout::toggled(self.layout), window, cx);
        if showing {
            self.prompts_pane
                .update(cx, |pane, cx| pane.focus_active_item(window, cx));
        }
        Ok(())
    }

    fn set_layout(&mut self, new: Layout, window: &mut Window, cx: &mut Context<Self>) {
        self.layout = new;
        self.apply_layout(window, cx);
        let (Some(path), Some(runtime)) = (self.record_path(cx), ChatRuntime::global(cx)) else {
            return;
        };
        let store = runtime.read(cx).store().clone();
        let write = store.update(cx, |store, cx| {
            store.update(
                path,
                move |record: &mut ChatRecord| {
                    record.layout = new;
                    Ok(())
                },
                cx,
            )
        });
        cx.spawn(async move |_, _| {
            if let Err(error) = write.await {
                log::warn!("chats: could not record the layout: {error}");
            }
        })
        .detach();
    }

    /// `chat: focus terminal`.
    pub fn focus_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_pane
            .update(cx, |pane, cx| pane.focus_active_item(window, cx));
    }

    /// `chat: focus prompts`. A hidden prompts pane is shown first (and the choice written).
    /// Refused with the text to show while `chats.prompt_pane` is false.
    pub fn focus_prompts(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if !ChatsSettings::get_global(cx).prompt_pane {
            return Err(PROMPT_PANE_OFF);
        }
        if !layout::shows_prompts(self.layout) {
            self.set_layout(Layout::Dual, window, cx);
        }
        self.prompts_pane
            .update(cx, |pane, cx| pane.focus_active_item(window, cx));
        Ok(())
    }

    /// Whether another window's view holds the chat, so this one shows a placeholder.
    fn held_elsewhere(&self, cx: &App) -> bool {
        ChatViews::active(cx)
            && ChatViews::holder(&self.chat_id, cx)
                .is_some_and(|holder| holder.entity_id() != self.self_id)
    }

    /// The text shown in place of the chat while another window shows it.
    pub fn placeholder_text(&self, cx: &App) -> Option<String> {
        if !self.held_elsewhere(cx) {
            return None;
        }
        let title = ChatRuntime::global(cx)
            .and_then(|runtime| {
                let store = runtime.read(cx).store().read(cx);
                Some(store.find(&self.chat_id)?.entry.record()?.name.to_string())
            })
            .unwrap_or_else(|| self.chat_id.clone());
        Some(format!("{SHOWN_ELSEWHERE}: {title}"))
    }

    /// Makes this view the one that shows the chat. The view that showed it drops its terminal
    /// view and shows the placeholder. A no-op while project sharing is off.
    pub fn claim(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !ChatViews::active(cx) {
            return;
        }
        let previous = ChatViews::holder(&self.chat_id, cx)
            .filter(|holder| holder.entity_id() != self.self_id);
        let previous_window = cx
            .try_global::<ChatViews>()
            .and_then(|views| views.claims.get(&self.chat_id).map(|(_, window)| *window));
        let me = cx.entity().downgrade();
        let handle = window.window_handle();
        if !cx.has_global::<ChatViews>() {
            cx.set_global(ChatViews::default());
        }
        cx.global_mut::<ChatViews>()
            .claims
            .insert(self.chat_id.clone(), (me, handle));
        if let (Some(previous), Some(previous_window)) = (previous, previous_window) {
            previous_window
                .update(cx, |_, window, cx| {
                    previous.update(cx, |view, cx| view.yield_terminal(window, cx))
                })
                .ok();
        }
        self.sync_terminal(window, cx);
        cx.notify();
    }

    /// Drops the terminal view: another window shows the chat now.
    fn yield_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(old) = self.terminal_view.take() {
            self.terminal_pane.update(cx, |pane, cx| {
                pane.remove_item(old.entity_id(), false, false, window, cx);
            });
        }
        cx.notify();
    }

    /// Shows the chat's terminal, and a new one after a resume gave the chat another.
    fn sync_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.held_elsewhere(cx) {
            return;
        }
        let Some(runtime) = ChatRuntime::global(cx) else {
            return;
        };
        let Some(terminal) = runtime
            .read(cx)
            .live(&self.chat_id)
            .map(|chat| chat.terminal().clone())
        else {
            // A closed chat keeps showing what its terminal last showed.
            return;
        };
        let current = self
            .terminal_view
            .as_ref()
            .map(|view| view.read(cx).terminal().clone());
        if current.as_ref() == Some(&terminal) {
            return;
        }
        let workspace = self.workspace.clone();
        let project = self.project.downgrade();
        let view = cx.new(|cx| TerminalView::new(terminal, workspace, None, project, window, cx));
        let old = self.terminal_view.replace(view.clone());
        self.terminal_pane.update(cx, |pane, cx| {
            pane.add_item(Box::new(view), false, false, None, window, cx);
            if let Some(old) = old {
                pane.remove_item(old.entity_id(), false, false, window, cx);
            }
        });
    }

    /// The prompts file of this chat: its `prompts_file`, else the `prompts.txt` of its scope.
    fn prompts_path(&self, cx: &App) -> Option<PathBuf> {
        let store = ChatRuntime::global(cx)?.read(cx).store().clone();
        let store = store.read(cx);
        let chat = store.find(&self.chat_id)?;
        Some(prompts_file(&chat.scope_dir, chat.entry.record()?))
    }

    /// The record names another prompts file than the pane shows: opens it in the pane instead.
    /// A prompts buffer with unsaved changes is never dropped: the pane keeps it, and its path,
    /// until it is saved or a later change finds it saved.
    fn follow_prompts_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.prompts_path(cx) else {
            return;
        };
        if self.loaded_prompts.as_ref() == Some(&path) {
            // The record is back on the file the pane shows: a load of another file still in
            // flight is stale, so it is cancelled rather than left to replace the pane.
            self.loading_prompts = None;
            self._loading_prompts = None;
            return;
        }
        if self.loading_prompts.as_ref() == Some(&path) || self.prompts_dirty(cx) {
            return;
        }
        self.load_prompts(window, cx);
    }

    /// Whether the item of the prompts pane has unsaved changes.
    fn prompts_dirty(&self, cx: &App) -> bool {
        self.prompts_pane
            .read(cx)
            .items()
            .any(|item| item.is_dirty(cx))
    }

    /// Opens the prompts file into the prompts pane. The file is created empty when it is not
    /// there, so the pane never shows an error for a fresh chat.
    fn load_prompts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.prompts_path(cx) else {
            return;
        };
        self.loading_prompts = Some(path.clone());
        let project = self.project.clone();
        let fs = self.fs.clone();
        self._loading_prompts = Some(cx.spawn_in(window, async move |this, cx| {
            let opened = async {
                fs.create_file(
                    &path,
                    CreateOptions {
                        overwrite: false,
                        ignore_if_exists: true,
                    },
                )
                .await?;
                project
                    .update(cx, |project, cx| project.open_local_buffer(&path, cx))
                    .await
            }
            .await;
            this.update_in(cx, |this, window, cx| {
                this.loading_prompts = None;
                if this.prompts_path(cx).as_ref() != Some(&path) {
                    return;
                }
                match opened {
                    Ok(buffer) => this.set_prompts_buffer(path, buffer, window, cx),
                    Err(error) => log::warn!("chats: could not open the prompts file: {error}"),
                }
            })
            .ok();
        }));
    }

    /// Shows `buffer`, the prompts file `path`, in the prompts pane, in place of the item there.
    /// Refused, keeping the item, when the item has unsaved changes.
    fn set_prompts_buffer(
        &mut self,
        path: PathBuf,
        buffer: Entity<Buffer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.prompts_dirty(cx) {
            log::info!(
                "chats: kept the unsaved prompts buffer instead of opening {}",
                path.display()
            );
            return;
        }
        let provider = prompt_pane_provider(cx);
        let item = provider.build_item(buffer.clone(), self.project.clone(), window, cx);
        self._prompts_observation = item
            .act_as::<Editor>(cx)
            .map(|editor| cx.observe(&editor, |_, _, cx| cx.notify()))
            .into_iter()
            .collect();
        // A kept unsaved buffer (see `follow_prompts_file`) gives way to the record's file as
        // soon as it is saved, not only on the next change of the record.
        self._prompts_observation.push(cx.subscribe_in(
            &buffer,
            window,
            |this, _, event: &BufferEvent, window, cx| {
                if matches!(event, BufferEvent::Saved) {
                    this.follow_prompts_file(window, cx);
                }
            },
        ));
        let focused = self
            .prompts_pane
            .focus_handle(cx)
            .contains_focused(window, cx);
        let new_id = item.item_id();
        self.prompts_pane.update(cx, |pane, cx| {
            let old: Vec<_> = pane
                .items()
                .map(|item| item.item_id())
                .filter(|id| *id != new_id)
                .collect();
            pane.add_item(item, false, focused, None, window, cx);
            for id in old {
                pane.remove_item(id, false, false, window, cx);
            }
        });
        self.loaded_prompts = Some(path);
        cx.notify();
    }

    /// The one line of the header: name, agent, type and state.
    pub fn header_text(&self, cx: &App) -> String {
        let (line, reason) = self.header_parts(cx);
        let tag = if reason.is_some() {
            ESTIMATED_SUFFIX
        } else {
            ""
        };
        format!("{line}{tag}")
    }

    /// The dump lines `state: <state> (<exact|estimated: reason>)` and `channel: off|pending|live`;
    /// empty when the chat is not running.
    pub fn channel_text(&self, cx: &App) -> String {
        let Some(live) = ChatRuntime::global(cx).and_then(|runtime| {
            let runtime = runtime.read(cx);
            runtime
                .live(&self.chat_id)
                .map(|live| (live.state(), live.estimate_reason(), live.channel()))
        }) else {
            return String::new();
        };
        let (state, reason, channel) = live;
        let source = match reason {
            Some(reason) => format!("estimated: {reason}"),
            None => "exact".to_string(),
        };
        let channel = match channel {
            ChannelStatus::Off => "off",
            ChannelStatus::Pending => "pending",
            ChannelStatus::Live => "live",
        };
        format!("state: {state} ({source})\nchannel: {channel}\n")
    }

    /// The header line without the estimated tag, and the reason the state is estimated.
    fn header_parts(&self, cx: &App) -> (String, Option<String>) {
        let Some(runtime) = ChatRuntime::global(cx) else {
            return (String::new(), None);
        };
        let runtime = runtime.read(cx);
        let line = runtime
            .store()
            .read(cx)
            .find(&self.chat_id)
            .and_then(|chat| chat.entry.record())
            .map(|record| {
                format!(
                    "{} - {} - {} - {}",
                    record.name,
                    record.agent,
                    record.chat_type,
                    runtime.state(&self.chat_id)
                )
            })
            .unwrap_or_default();
        let reason = runtime
            .live(&self.chat_id)
            .and_then(|live| live.estimate_reason())
            .filter(|_| !line.is_empty());
        (line, reason)
    }

    /// The provider's text about the prompts pane's item, for the header.
    pub fn mode_line(&self, cx: &App) -> Option<SharedString> {
        let item = self.prompts_pane.read(cx).active_item()?;
        prompt_pane_provider(cx).mode_line(item.as_ref(), cx)
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let (line, reason) = self.header_parts(cx);
        let mode_line = self.mode_line(cx);
        h_flex()
            .px_2()
            .py_1()
            .gap_2()
            .justify_between()
            .child(
                h_flex()
                    .gap_2()
                    .child(Label::new(line).size(LabelSize::Small).color(Color::Muted))
                    .children(reason.map(|reason| {
                        estimated_tag(ElementId::Name("chat-header-estimated".into()), reason)
                    }))
                    .children(mode_line.map(|mode_line| {
                        Label::new(mode_line)
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                    })),
            )
            .child(
                Button::new("chat-session-list", "Chats")
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SessionViewEvent::ShowList))),
            )
            .into_any_element()
    }
}

impl Render for SessionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self.render_header(cx);
        let panes = self
            .workspace
            .update(cx, |workspace, cx| {
                self.group
                    .render(
                        workspace.zoomed_item(),
                        &PaneRenderContext {
                            follower_states: &HashMap::default(),
                            active_pane: &self.active_pane,
                            app_state: workspace.app_state(),
                            project: workspace.project(),
                            workspace: &workspace.weak_handle(),
                        },
                        window,
                        cx,
                    )
                    .into_any_element()
            })
            .ok();
        if let Some(text) = self.placeholder_text(cx) {
            return v_flex()
                .id("chat-session")
                .key_context("ChatSession")
                .track_focus(&self.focus_handle)
                .size_full()
                .p_2()
                .child(Label::new(text).color(Color::Muted))
                .into_any_element();
        }
        v_flex()
            .id("chat-session")
            .key_context("ChatSession")
            .track_focus(&self.focus_handle)
            .size_full()
            .child(header)
            .child(v_flex().flex_1().size_full().children(panes))
            .into_any_element()
    }
}
