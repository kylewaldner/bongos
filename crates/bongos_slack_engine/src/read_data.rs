//! The conversation picker's data without a window: how a conversation is named
//! ([`conversation_label`]), its lines ([`ConversationEntry`], [`picker_entries`]) and the list
//! read through the [`SlackService`] ([`conversation_entries`]), so rate-limit waits, caches and
//! the token rules apply.

use bongos_slack_model::render::UserNames;
use bongos_slack_model::types::{Conversation, ConversationId, ConversationKind, UserId};
use gpui::{App, AsyncApp, Context, Entity, Task};

use crate::service::{SlackError, SlackService};

/// The most unknown users looked up for one page or one picker.
pub(crate) const MAX_USER_LOOKUPS: usize = 50;

/// How a conversation is named in the picker and the buffer title: `#name`, `@user` for a direct
/// message and `@a, @b` for a group direct message.
pub fn conversation_label(conversation: &Conversation, users: &UserNames) -> String {
    match conversation.kind {
        ConversationKind::Channel | ConversationKind::Private => {
            format!("#{}", conversation.name)
        }
        ConversationKind::Dm => {
            let name = conversation
                .user
                .as_ref()
                .map(|user| users.get(&user.0).unwrap_or(&user.0).to_string())
                .unwrap_or_else(|| conversation.id.to_string());
            format!("@{name}")
        }
        ConversationKind::GroupDm => {
            // Slack names a group direct message `mpdm-a--b--c-1`.
            let inner = conversation
                .name
                .strip_prefix("mpdm-")
                .unwrap_or(&conversation.name);
            let inner = match inner.rsplit_once('-') {
                Some((head, tail)) if tail.chars().all(|c| c.is_ascii_digit()) => head,
                _ => inner,
            };
            inner
                .split("--")
                .filter(|name| !name.is_empty())
                .map(|name| format!("@{name}"))
                .collect::<Vec<_>>()
                .join(", ")
        }
    }
}

/// One line of the conversation picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationEntry {
    /// `#name`, `@user` or `@a, @b`.
    pub label: String,
    pub id: ConversationId,
}

/// The picker lines for `conversations`, ordered by label.
pub fn picker_entries(conversations: &[Conversation], users: &UserNames) -> Vec<ConversationEntry> {
    let mut entries: Vec<ConversationEntry> = conversations
        .iter()
        .map(|conversation| ConversationEntry {
            label: conversation_label(conversation, users),
            id: conversation.id.clone(),
        })
        .collect();
    entries.sort_by(|a, b| a.label.cmp(&b.label).then_with(|| a.id.0.cmp(&b.id.0)));
    entries
}

/// The conversation list for the picker, in picker order. The service rereads the list when its
/// copy is older than five minutes (by its injected clock); the names of direct message partners
/// not seen yet are looked up.
pub fn conversation_entries(
    service: Entity<SlackService>,
    cx: &mut App,
) -> Task<Result<Vec<ConversationEntry>, SlackError>> {
    cx.spawn(async move |cx| {
        let conversations = ask(&service, cx, |service, cx| service.conversation_list(cx)).await?;
        let known = service.read_with(cx, |service, _| service.user_names());
        let unknown: Vec<UserId> = conversations
            .iter()
            .filter_map(|conversation| conversation.user.clone())
            .filter(|user| known.get(&user.0).is_none())
            .take(MAX_USER_LOOKUPS)
            .collect();
        for user in unknown {
            // A name that cannot be read leaves the id in the label.
            ask(&service, cx, |service, cx| service.user(user, cx))
                .await
                .ok();
        }
        let users = service.read_with(cx, |service, _| service.user_names());
        Ok(picker_entries(&conversations, &users))
    })
}

/// Runs `f` on the service and waits for the task it returns.
pub(crate) async fn ask<T: 'static>(
    service: &Entity<SlackService>,
    cx: &mut AsyncApp,
    f: impl FnOnce(&mut SlackService, &mut Context<SlackService>) -> Task<Result<T, SlackError>>,
) -> Result<T, SlackError> {
    service.update(cx, |service, cx| f(service, cx)).await
}
