//! Chat buffers: while the buffer model is on (`buffers.enabled`), a chat is an entry of the live
//! buffer registry, keyed by its chat id, and `chat: new`, `chat: open` and opening a chat from
//! the Chats list show it in the active window instead of the Chats panel. With the buffer model
//! off the panel shows chats as before.
//!
//! The buffer holds no state of its own. The runtime owns the chat's terminal and process, and
//! reads its bell, output and reports with no view, so a hidden chat still updates the Chats list.
//! A view, [`ChatBufferView`], is a terminal view over the runtime's terminal under a mode line;
//! dropping it never ends the chat. Killing the buffer closes the chat through
//! [`ChatRuntime::close`]: its record is kept, so the chat stays listed and resumes. While the CLI
//! is in the middle of a turn the kill asks first. A close that fails keeps the buffer and says
//! why.

use std::collections::HashMap;
use std::rc::Rc;

use anyhow::{Result, anyhow};
use bongos_buffers_core::live::{self, BufferKind, LiveBuffers};
use bongos_buffers_core::modes::{self, Mode, ModeKind, ModeRegistry};
use bongos_buffers_model::{BufferId, KillCheck, ModeName, RestoreRecord, ShowRule};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, Global,
    InteractiveElement as _, IntoElement, KeyContext, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, WeakEntity, Window,
};
use settings::Settings as _;
use terminal::Terminal;
use terminal_view::TerminalView;
use ui::{Color, Label, LabelCommon as _, LabelSize, h_flex, v_flex};
use util::ResultExt as _;
use workspace::Workspace;
use workspace::item::{Item, ItemEvent, ItemHandle};

use crate::{ChatRuntime, ChatRuntimeEvent, ChatsSettings};

/// The major mode of every chat buffer.
pub const CHAT_MODE: &str = "chat-mode";

/// The key context of a chat buffer's view.
pub const CHAT_BUFFER_CONTEXT: &str = "ChatBuffer";

/// Why a kill asks first while the CLI is in the middle of a turn.
pub const RUNNING_TURN_REASON: &str = "Chat has a running turn";

/// The buffer of each chat shown as one, by chat id. An id whose entry the registry dropped (the
/// buffer was killed) is stale and is replaced by the next show.
#[derive(Default)]
struct ChatBuffers {
    ids: HashMap<String, BufferId>,
}

impl Global for ChatBuffers {}

/// Registers `chat-mode` in the mode registry, once.
pub(crate) fn register_mode(cx: &mut App) {
    let registry = cx.default_global::<ModeRegistry>();
    let name = ModeName::new(CHAT_MODE);
    if !registry.contains(&name) {
        registry
            .register(Mode::new(
                name,
                ModeKind::Major,
                "A chat with an agent CLI, running in a terminal",
            ))
            .log_err();
    }
}

/// Whether chats open as buffers: `buffers.enabled` is on and the live buffer registry is
/// installed.
pub(crate) fn buffers_enabled(cx: &App) -> bool {
    live::enabled(cx) && LiveBuffers::global(cx).is_some()
}

/// The model side of a chat buffer: only the chat id. Everything else is read from the runtime and
/// the store.
pub struct ChatBuffer {
    chat_id: String,
}

impl ChatBuffer {
    pub fn new(chat_id: String) -> Self {
        Self { chat_id }
    }

    pub fn chat_id(&self) -> &str {
        &self.chat_id
    }
}

/// The name of `chat_id` on record, else its id.
fn chat_name(chat_id: &str, cx: &App) -> String {
    crate::commands::chat_name(chat_id, cx)
}

/// Whether `chat_id` runs (has a live chat in the runtime whose process has not exited).
fn is_running(chat_id: &str, cx: &App) -> bool {
    ChatRuntime::global(cx).is_some_and(|runtime| {
        runtime
            .read(cx)
            .live(chat_id)
            .is_some_and(|chat| !matches!(chat.state(), crate::ChatState::Exited { .. }))
    })
}

impl BufferKind for ChatBuffer {
    fn kind_name(&self) -> &'static str {
        "chat"
    }

    fn name(&self, cx: &App) -> SharedString {
        chat_name(&self.chat_id, cx).into()
    }

    fn major_mode(&self, _cx: &App) -> ModeName {
        ModeName::new(CHAT_MODE)
    }

    fn show_rule(&self) -> ShowRule {
        ShowRule::Moves
    }

    fn new_view(
        &self,
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Box<dyn ItemHandle>> {
        let chat_id = self.chat_id.clone();
        let workspace = workspace.downgrade();
        let view = cx.new(|cx| ChatBufferView::new(chat_id, workspace, window, cx));
        Some(Box::new(view))
    }

    fn kill_check(&self, cx: &App) -> KillCheck {
        let mid_turn = ChatRuntime::global(cx).is_some_and(|runtime| {
            runtime
                .read(cx)
                .live(&self.chat_id)
                .is_some_and(|chat| chat.is_mid_turn())
        });
        if mid_turn {
            KillCheck::Live(RUNNING_TURN_REASON.to_string())
        } else {
            KillCheck::Clean
        }
    }

    fn kill(&self, _window: &mut Window, cx: &mut App) -> gpui::Task<Result<()>> {
        gpui::Task::ready(close_chat(&self.chat_id, cx))
    }

    fn has_live_process(&self, cx: &App) -> bool {
        is_running(&self.chat_id, cx)
    }

    fn restore_record(&self, _cx: &App) -> Option<RestoreRecord> {
        // Chats come back through the Chats list and `chat: open`, which resume them.
        None
    }
}

/// Closes `chat_id` through the runtime, keeping its record. A chat that is not live has nothing
/// to close. Fails when the runtime is gone or does not close the chat.
fn close_chat(chat_id: &str, cx: &mut App) -> Result<()> {
    #[cfg(test)]
    if let Some(FailClose(reason)) = cx.try_global::<FailClose>() {
        return Err(anyhow!("{reason}"));
    }
    let Some(runtime) = ChatRuntime::global(cx) else {
        return Err(anyhow!("chats are off"));
    };
    if runtime.read(cx).live(chat_id).is_none() {
        return Ok(());
    }
    if runtime.update(cx, |runtime, cx| runtime.close(chat_id, cx)) {
        Ok(())
    } else {
        Err(anyhow!("the chat could not be closed"))
    }
}

/// Makes every chat close of a chat buffer fail with this reason, for a test.
#[cfg(test)]
pub(crate) struct FailClose(pub String);

#[cfg(test)]
impl Global for FailClose {}

/// The buffer of `chat_id`, registered when it has none yet (or its buffer was killed). `None`
/// while the registry is missing.
pub(crate) fn chat_buffer(
    chat_id: &str,
    project: Option<WeakEntity<project::Project>>,
    cx: &mut App,
) -> Option<BufferId> {
    let registry = LiveBuffers::global(cx)?;
    if let Some(id) = cx
        .try_global::<ChatBuffers>()
        .and_then(|buffers| buffers.ids.get(chat_id).copied())
        && registry.read(cx).kind(id).is_some()
    {
        return Some(id);
    }
    let kind: Rc<dyn BufferKind> = Rc::new(ChatBuffer::new(chat_id.to_string()));
    let id = live::register(kind, project, cx)?;
    cx.default_global::<ChatBuffers>()
        .ids
        .insert(chat_id.to_string(), id);
    Some(id)
}

/// Shows the buffer of `chat_id` in the active pane of `workspace`, registering it first when it
/// has none. Runs once the caller's update of the workspace ends. Returns whether the chat is
/// known (chats are on and a record has the id), which is when it is shown.
pub(crate) fn show_chat_buffer(
    chat_id: &str,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    if !ChatsSettings::get_global(cx).enabled {
        return false;
    }
    let known = ChatRuntime::global(cx)
        .is_some_and(|runtime| runtime.read(cx).store().read(cx).find(chat_id).is_some());
    if !known {
        return false;
    }
    let project = workspace.project().downgrade();
    let this = cx.entity();
    let chat_id = chat_id.to_string();
    window.defer(cx, move |window, cx| {
        let Some(id) = chat_buffer(&chat_id, Some(project), cx) else {
            return;
        };
        let pane = this.read(cx).active_pane().clone();
        live::show(id, &this, &pane, window, cx);
    });
    true
}

/// The chat id of the chat buffer `item` shows, when it is a chat buffer view.
pub(crate) fn chat_of_item(item: &dyn ItemHandle, cx: &App) -> Option<String> {
    item.act_as::<ChatBufferView>(cx)
        .map(|view| view.read(cx).chat_id.clone())
}

/// What a chat buffer view tells its pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatBufferViewEvent {
    /// The chat's name or state changed: the tab says so.
    Changed,
}

/// A view of a chat buffer: the mode line, and a terminal view over the terminal the runtime
/// holds for the chat. A closed chat keeps showing what its terminal last showed; a resumed one
/// shows its new terminal.
pub struct ChatBufferView {
    chat_id: String,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    terminal_view: Option<Entity<TerminalView>>,
    _subscriptions: Vec<Subscription>,
}

impl ChatBufferView {
    fn new(
        chat_id: String,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = Vec::new();
        if let Some(runtime) = ChatRuntime::global(cx) {
            subscriptions.push(cx.subscribe_in(
                &runtime,
                window,
                |this, _, event: &ChatRuntimeEvent, window, cx| {
                    let ChatRuntimeEvent::Changed(id) = event;
                    if *id == this.chat_id {
                        this.sync_terminal(window, cx);
                        cx.emit(ChatBufferViewEvent::Changed);
                        cx.notify();
                    }
                },
            ));
            let store = runtime.read(cx).store().clone();
            subscriptions.push(cx.observe(&store, |_, _, cx| {
                cx.emit(ChatBufferViewEvent::Changed);
                cx.notify();
            }));
        }
        let mut this = Self {
            chat_id,
            workspace,
            focus_handle: cx.focus_handle(),
            terminal_view: None,
            _subscriptions: subscriptions,
        };
        this.sync_terminal(window, cx);
        this
    }

    pub fn chat_id(&self) -> &str {
        &self.chat_id
    }

    /// The terminal view, once the chat has a terminal.
    pub fn terminal_view(&self) -> Option<&Entity<TerminalView>> {
        self.terminal_view.as_ref()
    }

    /// The chat's terminal while it runs.
    fn live_terminal(&self, cx: &App) -> Option<Entity<Terminal>> {
        let runtime = ChatRuntime::global(cx)?;
        let runtime = runtime.read(cx);
        runtime
            .live(&self.chat_id)
            .map(|chat| chat.terminal().clone())
    }

    /// Makes the terminal view show the chat's terminal, a new one after a resume.
    fn sync_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(terminal) = self.live_terminal(cx) else {
            return;
        };
        let current = self
            .terminal_view
            .as_ref()
            .map(|view| view.read(cx).terminal().clone());
        if current.as_ref() == Some(&terminal) {
            return;
        }
        let had_focus = self.focus_handle(cx).contains_focused(window, cx);
        let workspace = self.workspace.clone();
        let Some(project) = workspace
            .upgrade()
            .map(|workspace| workspace.read(cx).project().downgrade())
        else {
            return;
        };
        let view = cx.new(|cx| TerminalView::new(terminal, workspace, None, project, window, cx));
        self.terminal_view = Some(view.clone());
        if had_focus {
            window.focus(&view.focus_handle(cx), cx);
        }
        cx.notify();
    }

    /// The mode line: name, agent, type, state and the mode.
    pub fn mode_line(&self, cx: &App) -> String {
        let Some(runtime) = ChatRuntime::global(cx) else {
            return format!("{}  ({CHAT_MODE})", self.chat_id);
        };
        let runtime = runtime.read(cx);
        let state = runtime.state(&self.chat_id);
        let line = runtime
            .store()
            .read(cx)
            .find(&self.chat_id)
            .and_then(|chat| chat.entry.record())
            .map(|record| {
                format!(
                    "{} - {} - {} - {state}",
                    record.name, record.agent, record.chat_type
                )
            })
            .unwrap_or_else(|| format!("{} - {state}", self.chat_id));
        let estimated = runtime
            .live(&self.chat_id)
            .and_then(|live| live.estimate_reason())
            .map(|_| crate::list_view::ESTIMATED_SUFFIX)
            .unwrap_or("");
        format!("{line}{estimated}  ({CHAT_MODE})")
    }

    fn dispatch_context(&self, cx: &App) -> KeyContext {
        let mut context = KeyContext::new_with_defaults();
        context.add(CHAT_BUFFER_CONTEXT);
        if live::enabled(cx) {
            modes::apply(&mut context, &ModeName::new(CHAT_MODE), &[]);
        }
        context
    }
}

impl EventEmitter<ChatBufferViewEvent> for ChatBufferView {}

impl Focusable for ChatBufferView {
    /// The terminal's, so keys typed in the buffer reach the CLI.
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.terminal_view {
            Some(view) => view.focus_handle(cx),
            None => self.focus_handle.clone(),
        }
    }
}

impl Render for ChatBufferView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mode_line = h_flex().px_2().py_1().child(
            Label::new(self.mode_line(cx))
                .size(LabelSize::Small)
                .color(Color::Muted),
        );
        let body = match &self.terminal_view {
            Some(view) => v_flex().flex_1().size_full().child(view.clone()),
            None => v_flex().flex_1().size_full().p_2().child(
                Label::new(format!(
                    "{} is not running; chat: open resumes it",
                    chat_name(&self.chat_id, cx)
                ))
                .color(Color::Muted),
            ),
        };
        v_flex()
            .id("chat-buffer")
            .key_context(self.dispatch_context(cx))
            .track_focus(&self.focus_handle)
            .size_full()
            .child(body)
            .child(mode_line)
    }
}

impl Item for ChatBufferView {
    type Event = ChatBufferViewEvent;

    fn tab_content_text(&self, _: usize, cx: &App) -> SharedString {
        chat_name(&self.chat_id, cx).into()
    }

    fn to_item_events(event: &ChatBufferViewEvent, f: &mut dyn FnMut(ItemEvent)) {
        match event {
            ChatBufferViewEvent::Changed => f(ItemEvent::UpdateTab),
        }
    }

    fn major_mode(&self, _: &App) -> Option<ModeName> {
        Some(ModeName::new(CHAT_MODE))
    }

    fn is_dirty(&self, _: &App) -> bool {
        false
    }
}
