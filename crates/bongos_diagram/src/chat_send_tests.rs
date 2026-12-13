//! `diagram: send to chat`: the plan for the running chats, the line sent, and what a failed send
//! shows. The send itself is a fake that records what it was given.

use std::path::Path;
use std::sync::{Arc, Mutex};

use bongos_chat::{SendError, SendOptions, Sent};
use gpui::{Entity, Task, TestAppContext};
use project::Project;
use workspace::notifications::NotificationId;
use workspace::{AppState, Workspace};

use super::{Plan, deliver, message, plan};
use crate::actions::DiagramToast;

fn chats(ids: &[&str]) -> Vec<(String, String)> {
    ids.iter()
        .map(|id| (id.to_string(), format!("chat {id}")))
        .collect()
}

#[test]
fn the_line_is_the_canvas_path_and_the_request() {
    assert_eq!(
        message(Path::new("/tasks/l1/diagrams/flow.canvas")),
        "/tasks/l1/diagrams/flow.canvas: Respond to my notes on this diagram"
    );
}

#[test]
fn the_plan_follows_the_running_chats_and_the_review_mode() {
    assert_eq!(plan(chats(&["a"]), false), Plan::Send("a".to_string()));
    assert_eq!(plan(chats(&["a"]), true), Plan::Send("a".to_string()));
    assert_eq!(
        plan(chats(&["a", "b"]), false),
        Plan::Pick(chats(&["a", "b"]))
    );
    assert_eq!(plan(Vec::new(), true), Plan::NewReview);
    assert_eq!(plan(Vec::new(), false), Plan::Nothing);
}

type Seen = Arc<Mutex<Vec<(String, String, bool)>>>;

/// A sender that records its arguments and answers with `answer`.
fn recording(
    seen: &Seen,
    answer: Result<Sent, SendError>,
) -> impl FnOnce(&str, String, SendOptions, &mut gpui::App) -> Task<Result<Sent, SendError>> {
    let seen = seen.clone();
    move |id, text, options, _| {
        seen.lock()
            .unwrap()
            .push((id.to_string(), text, options.submit));
        Task::ready(answer)
    }
}

async fn workspace(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut gpui::VisualTestContext) {
    let app_state = cx.update(AppState::test);
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    cx.add_window_view(|window, cx| Workspace::new(None, project.clone(), app_state, window, cx))
}

fn toasts(workspace: &Entity<Workspace>, cx: &mut gpui::VisualTestContext) -> Vec<NotificationId> {
    workspace.read_with(cx, |workspace, _| workspace.notification_ids())
}

#[gpui::test]
async fn the_line_is_sent_without_submitting(cx: &mut TestAppContext) {
    let (workspace, cx) = workspace(cx).await;
    let seen: Seen = Arc::default();
    let line = message(Path::new("/tasks/l1/diagrams/flow.canvas"));
    let sent = Sent {
        submitted: false,
        confirmed: false,
        named: None,
    };

    let shown = workspace
        .update(cx, |_, cx| {
            deliver(recording(&seen, Ok(sent)), "c1", line.clone(), cx)
        })
        .await;
    cx.run_until_parked();

    assert_eq!(shown, None);
    assert_eq!(*seen.lock().unwrap(), [("c1".to_string(), line, false)]);
    assert!(!toasts(&workspace, cx).contains(&NotificationId::unique::<DiagramToast>()));
}

#[gpui::test]
async fn a_chat_that_is_not_running_shows_the_send_error_text(cx: &mut TestAppContext) {
    let (workspace, cx) = workspace(cx).await;
    let seen: Seen = Arc::default();
    let error = SendError::NotRunning {
        name: "Review chat".to_string(),
    };

    let shown = workspace
        .update(cx, |_, cx| {
            deliver(
                recording(&seen, Err(error.clone())),
                "c1",
                "text".to_string(),
                cx,
            )
        })
        .await;
    cx.run_until_parked();

    assert_eq!(shown, Some(error.to_string()));
    assert_eq!(shown.as_deref(), Some("Review chat is not running"));
    assert!(toasts(&workspace, cx).contains(&NotificationId::unique::<DiagramToast>()));
    assert_eq!(seen.lock().unwrap().len(), 1, "nothing else was sent");
}
