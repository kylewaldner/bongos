//! A hidden chat's bell reaches the inbox: when a bell makes a chat waiting while no window shows
//! its buffer (no pane has a view of it as its active tab), one inbox item says the chat waits.
//! Another bell while the chat still waits posts nothing; the chat has to leave the waiting state
//! first. A chat a window shows posts nothing, its window already says it waits. Nothing is posted
//! while the inbox is off.

use bongos_buffers_core::live;
use bongos_inbox_model::format::{Item, SUPPORTED_VERSION};
use bongos_inbox_model::maildir;
use chrono::{DateTime, Utc};
use gpui::App;

/// The source of the items; the inbox names a file after it.
pub const SOURCE: &str = "chats";
/// The kind of the item of a chat that waits on a person.
pub const KIND_WAITING: &str = "chat-waiting";
/// The extra field naming the chat.
pub const CHAT_FIELD: &str = "chat";

/// Where the items go instead of the inbox, for a test.
#[cfg(test)]
pub(crate) struct InboxSink(pub std::rc::Rc<dyn Fn(&Item, &mut App)>);

#[cfg(test)]
impl gpui::Global for InboxSink {}

/// The inbox item of the chat `chat_id`, named `name`, which a bell made waiting.
pub fn waiting_item(chat_id: &str, name: &str, created: DateTime<Utc>) -> Item {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    Item {
        version: SUPPORTED_VERSION,
        kind: KIND_WAITING.to_string(),
        created,
        source: SOURCE.to_string(),
        group: None,
        target: None,
        summary: format!("Chat {name} is waiting for you"),
        actions: Vec::new(),
        extra: vec![(CHAT_FIELD.to_string(), chat_id.to_string())],
        body: format!("The chat {name} rang its bell while hidden; C-x b {name} shows it.\n"),
        body_loaded: true,
    }
}

/// Whether a window shows the chat's buffer: a view of it is the active tab of a pane. A view
/// behind another tab, or no view at all, is not seen.
fn is_seen(chat_id: &str, cx: &App) -> bool {
    let Some(id) = crate::buffer::existing_chat_buffer(chat_id, cx) else {
        return false;
    };
    live::views_of(id, cx)
        .into_iter()
        .any(|(_, workspace, item)| {
            workspace.upgrade().is_some_and(|workspace| {
                workspace.read(cx).panes().iter().any(|pane| {
                    pane.read(cx)
                        .active_item()
                        .is_some_and(|active| active.item_id() == item.item_id())
                })
            })
        })
}

/// A bell made `chat_id` waiting: posts its item when no window shows the chat.
pub(crate) fn bell_waiting(chat_id: &str, cx: &mut App) {
    if is_seen(chat_id, cx) {
        return;
    }
    let name = crate::commands::chat_name(chat_id, cx);
    let item = waiting_item(chat_id, &name, Utc::now());
    #[cfg(test)]
    if let Some(sink) = cx.try_global::<InboxSink>().map(|sink| sink.0.clone()) {
        sink(&item, cx);
        return;
    }
    let Some(inbox) = bongos_inbox_engine::Inbox::global(cx) else {
        return;
    };
    let inbox = inbox.read(cx);
    if !inbox.is_enabled() {
        return;
    }
    let root = inbox.dirs().root.clone();
    if let Err(error) = maildir::ensure_layout(&root).and_then(|()| maildir::deliver(&root, &item))
    {
        log::error!("chats: posting the inbox item of chat {chat_id}: {error}");
    }
}
