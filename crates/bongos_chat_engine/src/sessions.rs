//! The seam between the running chats and the callers that only read them (the MCP server, the
//! Slack bridge). The app installs its chat runtime as the [`ChatSessions`] with [`set_global`];
//! a process with no chat runtime installs nothing, and every reader then acts as with no chat
//! open.

use std::sync::Arc;

use gpui::{App, Global, Subscription};

/// What a reader may ask the running chats.
pub trait ChatSessions: 'static {
    /// The task chat `chat_id` belongs to, `None` for an unknown chat or one on no task.
    fn task_id(&self, chat_id: &str, cx: &App) -> Option<String>;

    /// The ids of the chats whose process runs now.
    fn running_ids(&self, cx: &App) -> Vec<String>;

    /// Calls `on_change(chat_id, running, cx)` whenever a chat's live state changes, for as long
    /// as the returned subscription is kept.
    fn observe(
        &self,
        on_change: Box<dyn Fn(&str, bool, &mut App) + 'static>,
        cx: &mut App,
    ) -> Subscription;
}

struct GlobalChatSessions(Arc<dyn ChatSessions>);

impl Global for GlobalChatSessions {}

/// The installed sessions, `None` when no chat runtime runs in this process.
pub fn global(cx: &App) -> Option<Arc<dyn ChatSessions>> {
    cx.try_global::<GlobalChatSessions>()
        .map(|global| global.0.clone())
}

/// Installs `sessions` as the global one, replacing any earlier one.
pub fn set_global(sessions: Arc<dyn ChatSessions>, cx: &mut App) {
    cx.set_global(GlobalChatSessions(sessions));
}

/// The task chat `chat_id` belongs to, `None` with no sessions installed.
pub fn task_id(chat_id: &str, cx: &App) -> Option<String> {
    global(cx).and_then(|sessions| sessions.task_id(chat_id, cx))
}
