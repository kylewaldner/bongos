//! `diagram: send to chat`: puts "<canvas path>: Respond to my notes on this diagram" into a chat
//! of the diagram's task, without pressing Enter, so the person reads it and submits. The chat is
//! the task's most recently active running one; with several running, the person picks; with
//! none, a review diagram starts a review chat (`chat: new review`) and any other says there is
//! no running chat. A send that fails is shown as a toast with the error's own text and nothing
//! else happens.

use std::path::Path;

use bongos_chat::model::timestamp_utc;
use bongos_chat::{ChatRuntime, SendError, SendOptions, Sent};
use bongos_diagram_model::DiagramKind;
use bongos_work::WorkStore;
use bongos_work_model::Visibility;
use gpui::{App, Context, Entity, Task, Window};
use settings::Settings as _;
use workspace::Workspace;

use crate::DiagramSettings;
use crate::actions::{NO_DIAGRAM_MESSAGE, show_toast};
use crate::store::DiagramStore;
use crate::store::artifacts::diagram_visibility;
use crate::store::disk::canvas_path;

/// What the person asks the chat for, after the canvas path.
pub const REQUEST: &str = "Respond to my notes on this diagram";

/// The toast when the task has no running chat and the diagram is not a review.
pub const NO_CHAT_MESSAGE: &str = "No running chat on this task";

/// The toast when the diagram is human-only: its path is not put into an agent's chat.
pub const NOT_SHARED_MESSAGE: &str = "This diagram is not shared with agents";

/// Whether the diagram `slug` of the task `task_id` is shared with agents. When the work store
/// cannot say, it is not.
pub(crate) fn shared_with_agents(
    work: Option<&Entity<WorkStore>>,
    task_id: &str,
    slug: &str,
    cx: &App,
) -> bool {
    work.and_then(|work| work.read(cx).snapshot())
        .and_then(|tree| {
            let task = tree.task_by_id(task_id)?;
            Some(diagram_visibility(task, slug) == Visibility::Shared)
        })
        .unwrap_or(false)
}

/// The line `diagram: send to chat` puts in the chat.
pub fn message(canvas: &Path) -> String {
    format!("{}: {REQUEST}", canvas.display())
}

/// A running chat of the task: its id and the label the picker shows.
pub type RunningChat = (String, String);

/// What `diagram: send to chat` does with the running chats of the task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Send to this chat.
    Send(String),
    /// Ask which of these chats.
    Pick(Vec<RunningChat>),
    /// Start a review chat.
    NewReview,
    /// Say there is no running chat.
    Nothing,
}

/// The plan for `chats` (most recently active first) and a diagram that is `review` or not.
pub fn plan(chats: Vec<RunningChat>, review: bool) -> Plan {
    match chats.len() {
        0 if review => Plan::NewReview,
        0 => Plan::Nothing,
        1 => Plan::Send(
            chats
                .into_iter()
                .next()
                .map(|chat| chat.0)
                .unwrap_or_default(),
        ),
        _ => Plan::Pick(chats),
    }
}

/// The running, open chats of the task `task_id`, most recently active first. Empty without a
/// chat runtime.
pub fn running_chats(task_id: &str, cx: &App) -> Vec<RunningChat> {
    let Some(runtime) = ChatRuntime::global(cx) else {
        return Vec::new();
    };
    let runtime = runtime.read(cx);
    let store = runtime.store().read(cx);
    let activity = runtime.live_activity();
    let mut chats: Vec<_> = store
        .index()
        .values()
        .filter(|chat| chat.task_id.as_deref() == Some(task_id))
        .filter_map(|chat| chat.entry.record())
        .filter(|record| !record.archived && runtime.live(&record.id).is_some())
        .collect();
    chats.sort_by(|a, b| {
        let time = |record: &bongos_chat::model::ChatRecord| {
            timestamp_utc(activity.get(&record.id).unwrap_or(&record.last_active))
        };
        time(b).cmp(&time(a)).then_with(|| a.id.cmp(&b.id))
    });
    chats
        .into_iter()
        .map(|record| {
            let label = format!(
                "{}  [{}, {}, {}]",
                record.name,
                record.agent,
                record.chat_type,
                runtime.state(&record.id)
            );
            (record.id.clone(), label)
        })
        .collect()
}

/// Sends `message` to the chat `id` with `sender` (`bongos_chat::send` outside tests), without
/// submitting. A [`SendError`] is shown as a toast with its text; the task resolves with that text,
/// or `None` when the send went through.
pub(crate) fn deliver<S>(
    sender: S,
    id: &str,
    message: String,
    cx: &mut Context<Workspace>,
) -> Task<Option<String>>
where
    S: FnOnce(&str, String, SendOptions, &mut App) -> Task<Result<Sent, SendError>>,
{
    let sent = sender(id, message, SendOptions { submit: false }, cx);
    cx.spawn(async move |workspace, cx| {
        let error = sent.await.err()?.to_string();
        let shown = error.clone();
        workspace
            .update(cx, |workspace, cx| show_toast(workspace, shown, cx))
            .ok()?;
        Some(error)
    })
}

/// `diagram: send to chat` on the diagram open now.
pub fn send_to_chat(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let (store, work) = (DiagramStore::global(cx), WorkStore::global(cx));
    send_with(workspace, store, work, window, cx);
}

/// [`send_to_chat`] with the diagram store and the work store given. Returns the text of the
/// toast it showed when it stopped there, else `None`.
pub(crate) fn send_with(
    workspace: &mut Workspace,
    store: Option<Entity<DiagramStore>>,
    work: Option<Entity<WorkStore>>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<&'static str> {
    let open = store.as_ref().and_then(|store| {
        let store = store.read(cx);
        let active = store.active()?.clone();
        let review = store
            .diagram(&active.task_dir, &active.slug)
            .and_then(|diagram| diagram.bongos.as_ref()?.kind.clone())
            == Some(DiagramKind::Review);
        Some((active, review))
    });
    let Some((active, review)) = open else {
        show_toast(workspace, NO_DIAGRAM_MESSAGE.to_string(), cx);
        return Some(NO_DIAGRAM_MESSAGE);
    };
    if !shared_with_agents(work.as_ref(), &active.task_id, &active.slug, cx) {
        show_toast(workspace, NOT_SHARED_MESSAGE.to_string(), cx);
        return Some(NOT_SHARED_MESSAGE);
    }
    // A sketch is handed to a chat with its own prompt; with `diagram.freeform` off it is shown, and
    // sent, like any other diagram.
    if DiagramSettings::try_get(cx).is_some_and(|settings| settings.freeform)
        && is_freeform(store.as_ref(), &active, cx)
        && crate::freeform::handoff::send(workspace, &active, window, cx)
    {
        return None;
    }
    let line = message(&canvas_path(&active.task_dir, &active.slug));
    match plan(running_chats(&active.task_id, cx), review) {
        Plan::Send(id) => deliver(bongos_chat::send, &id, line, cx).detach(),
        Plan::Pick(chats) => {
            let (ids, labels): (Vec<String>, Vec<String>) = chats.into_iter().unzip();
            bongos_work::pick(
                workspace,
                "Send to which chat?",
                labels,
                0,
                Box::new(move |index, _, _, cx| {
                    if let Some(id) = ids.get(index) {
                        deliver(bongos_chat::send, id, line, cx).detach();
                    }
                }),
                window,
                cx,
            );
        }
        Plan::NewReview => {
            window.dispatch_action(Box::new(bongos_chat::chat::NewReview), cx);
        }
        Plan::Nothing => {
            show_toast(workspace, NO_CHAT_MESSAGE.to_string(), cx);
            return Some(NO_CHAT_MESSAGE);
        }
    }
    None
}

/// Whether the diagram `active` is a freeform one.
fn is_freeform(
    store: Option<&Entity<DiagramStore>>,
    active: &crate::store::ActiveDiagram,
    cx: &App,
) -> bool {
    store
        .and_then(|store| store.read(cx).diagram(&active.task_dir, &active.slug))
        .is_some_and(|diagram| diagram.is_freeform())
}

/// Registers this part of diagrams; nothing to register: the action is the workspace's.
pub fn register(_cx: &mut App) {}

#[cfg(test)]
#[path = "chat_send_tests.rs"]
mod tests;
