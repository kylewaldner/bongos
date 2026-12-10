//! Send to chat for a sketch: the pick rows, the first line, and the send, with a fake start and a
//! fake send that record what they were given.

use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use bongos_chat::model::Agent;
use bongos_chat::{SendError, SendOptions, Sent};
use gpui::{Entity, Task, TestAppContext};
use project::Project;
use workspace::notifications::NotificationId;
use workspace::{AppState, Workspace};

use super::{Io, NEW_CLAUDE, NEW_CODEX, Target, initial_text, path_line, rows, submit, target};
use crate::actions::DiagramToast;
use crate::chat_send::{NOT_SHARED_MESSAGE, shared_with_agents};

fn chats(ids: &[&str]) -> Vec<(String, String)> {
    ids.iter()
        .map(|id| (id.to_string(), format!("chat {id}")))
        .collect()
}

#[test]
fn two_running_chats_are_listed_with_the_two_new_sessions() {
    let running = chats(&["a", "b"]);
    assert_eq!(
        rows(&running),
        ["chat a", "chat b", NEW_CLAUDE, NEW_CODEX].map(String::from)
    );
    assert_eq!(target(&running, 1), Some(Target::Chat("b".to_string())));
    assert_eq!(target(&running, 2), Some(Target::New(Agent::Claude)));
    assert_eq!(target(&running, 3), Some(Target::New(Agent::Codex)));
    assert_eq!(target(&running, 4), None);
}

#[test]
fn without_a_running_chat_only_the_new_sessions_are_listed() {
    assert_eq!(rows(&[]), [NEW_CLAUDE, NEW_CODEX].map(String::from));
    assert_eq!(target(&[], 0), Some(Target::New(Agent::Claude)));
}

#[test]
fn the_first_line_names_the_canvas_the_outline_and_the_notes() {
    let task = Path::new("/tasks/l1");
    assert_eq!(
        path_line(task, "flow"),
        "/tasks/l1/diagrams/flow.canvas (outline: /tasks/l1/diagrams/flow.outline.md, \
         notes: /tasks/l1/notes/flow)"
    );
    assert_eq!(
        initial_text(task, "flow", "Read the sketch."),
        format!("{}\nRead the sketch.", path_line(task, "flow"))
    );
}

#[test]
fn a_diagram_nobody_can_say_is_shared_is_not() {
    // Human-only diagrams are refused before any pick by this answer.
    let cx = &mut gpui::TestAppContext::single();
    cx.update(|cx| assert!(!shared_with_agents(None, "l1", "flow", cx)));
}

type Starts = Arc<Mutex<Vec<(String, Agent)>>>;
type Sends = Arc<Mutex<Vec<(String, String, bool)>>>;

fn fake(starts: &Starts, sends: &Sends, answer: Result<Sent, SendError>) -> Io {
    let (starts, sends) = (starts.clone(), sends.clone());
    Io {
        send: Rc::new(move |id, text, options: SendOptions, _| {
            sends
                .lock()
                .unwrap()
                .push((id.to_string(), text, options.submit));
            Task::ready(answer.clone())
        }),
        start: Rc::new(move |task, agent, _, _| {
            starts.lock().unwrap().push((task.to_string(), agent));
            Task::ready(Ok("new-chat".to_string()))
        }),
    }
}

fn went_through() -> Result<Sent, SendError> {
    Ok(Sent {
        submitted: true,
        confirmed: true,
        named: None,
    })
}

async fn workspace(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut gpui::VisualTestContext) {
    let app_state = cx.update(AppState::test);
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    cx.add_window_view(|window, cx| Workspace::new(None, project.clone(), app_state, window, cx))
}

fn toasted(workspace: &Entity<Workspace>, cx: &mut gpui::VisualTestContext) -> bool {
    workspace.read_with(cx, |workspace, _| {
        workspace
            .notification_ids()
            .contains(&NotificationId::unique::<DiagramToast>())
    })
}

fn always() -> Rc<dyn Fn(&gpui::App) -> bool> {
    Rc::new(|_| true)
}

#[gpui::test]
async fn a_running_chat_gets_the_edited_message_submitted(cx: &mut TestAppContext) {
    let (workspace, cx) = workspace(cx).await;
    let (starts, sends) = (Starts::default(), Sends::default());
    let text = format!("{}\nedited prompt", path_line(Path::new("/t"), "flow"));

    let shown = workspace
        .update(cx, |_, cx| {
            submit(
                fake(&starts, &sends, went_through()),
                "l1".into(),
                Target::Chat("c1".into()),
                text.clone(),
                Task::ready(Ok(())),
                always(),
                cx,
            )
        })
        .await;

    assert_eq!(shown, None);
    assert!(starts.lock().unwrap().is_empty());
    assert_eq!(*sends.lock().unwrap(), [("c1".to_string(), text, true)]);
    assert!(!toasted(&workspace, cx));
}

#[gpui::test]
async fn a_new_codex_session_is_started_then_sent_to(cx: &mut TestAppContext) {
    let (workspace, cx) = workspace(cx).await;
    let (starts, sends) = (Starts::default(), Sends::default());

    workspace
        .update(cx, |_, cx| {
            submit(
                fake(&starts, &sends, went_through()),
                "l1".into(),
                Target::New(Agent::Codex),
                "message".into(),
                Task::ready(Ok(())),
                always(),
                cx,
            )
        })
        .await;

    assert_eq!(*starts.lock().unwrap(), [("l1".to_string(), Agent::Codex)]);
    assert_eq!(
        *sends.lock().unwrap(),
        [("new-chat".to_string(), "message".to_string(), true)]
    );
}

#[gpui::test]
async fn a_send_error_is_a_toast_and_nothing_else_is_sent(cx: &mut TestAppContext) {
    let (workspace, cx) = workspace(cx).await;
    let (starts, sends) = (Starts::default(), Sends::default());
    let error = SendError::NotSubmitted {
        name: "Chat".to_string(),
    };

    let shown = workspace
        .update(cx, |_, cx| {
            submit(
                fake(&starts, &sends, Err(error.clone())),
                "l1".into(),
                Target::Chat("c1".into()),
                "message".into(),
                Task::ready(Ok(())),
                always(),
                cx,
            )
        })
        .await;

    assert_eq!(shown, Some(error.to_string()));
    assert!(toasted(&workspace, cx));
    assert_eq!(sends.lock().unwrap().len(), 1);
}

#[gpui::test]
async fn a_stale_outline_refuses_the_send_before_a_session_starts(cx: &mut TestAppContext) {
    let (workspace, cx) = workspace(cx).await;
    let (starts, sends) = (Starts::default(), Sends::default());

    let shown = workspace
        .update(cx, |_, cx| {
            submit(
                fake(&starts, &sends, went_through()),
                "l1".into(),
                Target::New(Agent::Claude),
                "message".into(),
                Task::ready(Err("the outline was not written".into())),
                always(),
                cx,
            )
        })
        .await;

    assert_eq!(shown.as_deref(), Some("the outline was not written"));
    assert!(toasted(&workspace, cx));
    assert!(starts.lock().unwrap().is_empty() && sends.lock().unwrap().is_empty());
}

#[gpui::test]
async fn a_diagram_made_human_only_meanwhile_sends_nothing(cx: &mut TestAppContext) {
    let (workspace, cx) = workspace(cx).await;
    let (starts, sends) = (Starts::default(), Sends::default());

    let shown = workspace
        .update(cx, |_, cx| {
            submit(
                fake(&starts, &sends, went_through()),
                "l1".into(),
                Target::New(Agent::Claude),
                "message".into(),
                Task::ready(Ok(())),
                Rc::new(|_| false),
                cx,
            )
        })
        .await;

    assert_eq!(shown.as_deref(), Some(NOT_SHARED_MESSAGE));
    assert!(starts.lock().unwrap().is_empty() && sends.lock().unwrap().is_empty());
}
