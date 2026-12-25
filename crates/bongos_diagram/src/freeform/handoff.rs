//! Send to chat for a sketch: the chat pick, the prompt, and the send.
//!
//! `diagram: send to chat` on a shared freeform diagram asks which chat (the task's running ones,
//! then "New Claude session" and "New Codex session"), then asks for the message: a first line
//! naming the canvas, its outline and its notes, and `diagram.handoff_prompt` after it, to edit.
//! RET sends it and submits it. Before anything is started or sent the outline is written again
//! ([`outline_file::ensure_current`]) and the diagram's visibility is read again; either one failing
//! is a toast and nothing reaches a chat. A new session is started only then, and a failed start or
//! send is a toast; nothing is retried, so a message is never sent twice. A human-only diagram is
//! refused before the pick.

use std::path::Path;
use std::rc::Rc;

use bongos_chat::model::Agent;
use bongos_chat::{SendError, SendOptions, Sent};
use bongos_work::WorkStore;
use bongos_work_model::layout::NOTES_DIR;
use gpui::{AnyElement, App, Context, Div, Task, Window};
use settings::Settings as _;
use workspace::Workspace;

use crate::DiagramSettings;
use crate::actions::show_toast;
use crate::chat_send::{RunningChat, running_chats, shared_with_agents};
use crate::freeform::outline_file;
use crate::store::ActiveDiagram;
use crate::store::disk::{canvas_path, outline_path};
use crate::view::DiagramView;

/// The pick row that starts a Claude session.
pub const NEW_CLAUDE: &str = "New Claude session";

/// The pick row that starts a Codex session.
pub const NEW_CODEX: &str = "New Codex session";

/// The kind of chat a new session is.
pub const CHAT_TYPE: &str = "implement";

/// What every freeform tab keeps for this part.
#[derive(Default)]
pub struct State;

/// Registers this part at start-up.
pub fn register(_cx: &mut App) {}

/// Adds this part's actions and listeners to the root `div` of a freeform tab.
pub fn bind(root: Div, _cx: &Context<DiagramView>) -> Div {
    root
}

/// What this part adds to the paint of a freeform tab.
pub fn overlay(_view: &DiagramView, _cx: &Context<DiagramView>) -> Option<AnyElement> {
    None
}

/// Where the message goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// This running chat.
    Chat(String),
    /// A chat started for it, of this agent.
    New(Agent),
}

/// The rows of the pick: the labels of `chats`, then the two new sessions.
pub fn rows(chats: &[RunningChat]) -> Vec<String> {
    chats
        .iter()
        .map(|chat| chat.1.clone())
        .chain([NEW_CLAUDE.to_string(), NEW_CODEX.to_string()])
        .collect()
}

/// The target of the pick row `index` over `chats`.
pub fn target(chats: &[RunningChat], index: usize) -> Option<Target> {
    match index.checked_sub(chats.len()) {
        None => chats.get(index).map(|chat| Target::Chat(chat.0.clone())),
        Some(0) => Some(Target::New(Agent::Claude)),
        Some(1) => Some(Target::New(Agent::Codex)),
        Some(_) => None,
    }
}

/// The first line of the message: the canvas, its outline and its notes.
pub fn path_line(task_dir: &Path, slug: &str) -> String {
    format!(
        "{} (outline: {}, notes: {})",
        canvas_path(task_dir, slug).display(),
        outline_path(task_dir, slug).display(),
        task_dir.join(NOTES_DIR).join(slug).display()
    )
}

/// What the prompt starts with: the path line, then the template.
pub fn initial_text(task_dir: &Path, slug: &str, template: &str) -> String {
    format!("{}\n{template}", path_line(task_dir, slug))
}

/// What reaches the chats and the clock of a send; the app's own, or a test's.
#[derive(Clone)]
pub(crate) struct Io {
    pub send: Rc<dyn Fn(&str, String, SendOptions, &mut App) -> Task<Result<Sent, SendError>>>,
    pub start: Rc<
        dyn Fn(&str, Agent, &Workspace, &mut Context<Workspace>) -> Task<Result<String, String>>,
    >,
}

impl Io {
    fn app() -> Self {
        Self {
            send: Rc::new(bongos_chat::send),
            start: Rc::new(|task_id, agent, workspace, cx| {
                bongos_chat::start_chat_for_handoff_shown(task_id, agent, CHAT_TYPE, workspace, cx)
            }),
        }
    }
}

/// Sends `text` to `target` and submits it, once `outline` has resolved well and `shared` says the
/// diagram is still shared with agents. Every failure is a toast, with its text returned; nothing
/// is sent after one. `None` when the message went through.
pub(crate) fn submit(
    io: Io,
    task_id: String,
    target: Target,
    text: String,
    outline: Task<Result<(), String>>,
    shared: Rc<dyn Fn(&App) -> bool>,
    cx: &mut Context<Workspace>,
) -> Task<Option<String>> {
    cx.spawn(async move |workspace, cx| {
        let result = async {
            outline.await?;
            if !cx.update(|cx| shared(cx)) {
                return Err(crate::chat_send::NOT_SHARED_MESSAGE.to_string());
            }
            let id = match target {
                Target::Chat(id) => id,
                Target::New(agent) => {
                    let started = workspace
                        .update(cx, |workspace, cx| {
                            (io.start)(&task_id, agent, workspace, cx)
                        })
                        .map_err(|error| error.to_string())?;
                    started.await?
                }
            };
            let sent = cx.update(|cx| (io.send)(&id, text, SendOptions { submit: true }, cx));
            sent.await.map(drop).map_err(|error| error.to_string())
        }
        .await;
        let error = result.err()?;
        let shown = error.clone();
        workspace
            .update(cx, |workspace, cx| show_toast(workspace, shown, cx))
            .ok()?;
        Some(error)
    })
}

/// `diagram: send to chat` on the freeform diagram `active`. True when this part took the send;
/// false leaves it to the send of review diagrams.
pub fn send(
    workspace: &mut Workspace,
    active: &ActiveDiagram,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    ask_which(workspace, active, Io::app(), window, cx)
}

pub(crate) fn ask_which(
    workspace: &mut Workspace,
    active: &ActiveDiagram,
    io: Io,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    let view = workspace
        .active_item_as::<DiagramView>(cx)
        .filter(|view| view.read(cx).row().slug == active.slug);
    let Some(view) = view else {
        return false;
    };
    let Some(template) =
        DiagramSettings::try_get(cx).map(|settings| settings.handoff_prompt.clone())
    else {
        return false;
    };
    let chats = running_chats(&active.task_id, cx);
    let labels = rows(&chats);
    let initial = initial_text(&active.task_dir, &active.slug, &template);
    let (task_id, slug) = (active.task_id.clone(), active.slug.clone());
    bongos_work::pick(
        workspace,
        "Send to which chat?",
        labels,
        0,
        Box::new(move |index, workspace, window, cx| {
            let Some(target) = target(&chats, index) else {
                return;
            };
            bongos_work::ask(
                workspace,
                "Message to the chat",
                &initial,
                false,
                Box::new(move |text, _, _, cx| {
                    let outline =
                        view.update(cx, |view, cx| outline_file::ensure_current(view, cx));
                    let shared: Rc<dyn Fn(&App) -> bool> = {
                        let (task_id, slug) = (task_id.clone(), slug);
                        Rc::new(move |cx| {
                            shared_with_agents(WorkStore::global(cx).as_ref(), &task_id, &slug, cx)
                        })
                    };
                    submit(io, task_id, target, text, outline, shared, cx).detach();
                }),
                window,
                cx,
            );
        }),
        window,
        cx,
    );
    true
}

#[cfg(test)]
#[path = "handoff_tests.rs"]
mod tests;
