//! `list_chats`: the chats of a task or project, with their state.
//!
//! Whether a chat is running (has a live process) is a fact of the chat runtime, which this crate
//! does not depend on. The host asks a [`ChatLiveness`] for it; until one is set with
//! [`ToolHost::set_chat_liveness`], nothing is live.

use bongos_chat_model::{chat_lists, read_scope_chats, timestamp_utc};
use bongos_mcp_model::{ListChatsInput, parse_input};
use serde_json::json;

use super::notes::resolve_scope;
use super::{CallOutcome, ToolContext, ToolHost, WriteCall};

/// Answers whether a chat has a live process. Implemented by the chat runtime and handed to the
/// host, so `list_chats` can report state "running".
pub trait ChatLiveness: Send + Sync {
    fn is_live(&self, chat_id: &str) -> bool;
}

/// `list_chats`: open chats, and archived ones with `include_archived`; each with id, name,
/// agent, state ("running", "open" or "archived") and last activity in Unix milliseconds.
pub fn list_chats(
    host: &mut ToolHost,
    call: WriteCall,
    cx: &mut gpui::Context<ToolHost>,
) -> gpui::Task<CallOutcome> {
    let result = (|| {
        let input: ListChatsInput = parse_input(call.input.clone())?;
        let tree = host.snapshot(cx)?;
        let context = ToolContext {
            tree: &tree,
            identity: &call.identity,
        };
        let scope = resolve_scope(&context, input.task.as_deref(), input.project.as_deref())?;
        context.check(&scope.target)?;
        let entries = read_scope_chats(&scope.dir).map_err(|error| error.to_string())?;
        let lists = chat_lists(&entries, &Default::default());
        let archived = if input.include_archived.unwrap_or(false) {
            lists.archived
        } else {
            Vec::new()
        };
        let chats: Vec<_> = lists
            .open
            .into_iter()
            .chain(archived)
            .filter_map(|entry| entry.record())
            .map(|record| {
                let live = host
                    .liveness
                    .as_ref()
                    .is_some_and(|liveness| liveness.is_live(&record.id));
                let state = if live {
                    "running"
                } else if record.archived {
                    "archived"
                } else {
                    "open"
                };
                json!({
                    "id": record.id,
                    "name": record.name,
                    "agent": record.agent,
                    "state": state,
                    "last_active": timestamp_utc(&record.last_active)
                        .map(|time| time.timestamp_millis())
                        .unwrap_or(0),
                })
            })
            .collect();
        Ok(json!({ "chats": chats }))
    })();
    gpui::Task::ready(CallOutcome::plain(result))
}
