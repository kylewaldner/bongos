//! Send to chat for a sketch: the pick rows, the first line, and the send, with a fake start and a
//! fake send that record what they were given.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use bongos_chat::chat::NewReview;
use bongos_chat::model::Agent;
use bongos_chat::{SendError, SendOptions, Sent};
use bongos_diagram_model::{Diagram, DiagramKind, DiagramMeta, Direction, render};
use bongos_work::{WorkDirs, WorkSettings, WorkStore};
use bongos_work_model::commands::Context as WorkContext;
use bongos_work_model::{PersonAtKeyboard, layout};
use fs::RealFs;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, Task, TestAppContext,
    VisualTestContext,
};
use project::Project;
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;
use workspace::notifications::NotificationId;
use workspace::{AppState, MultiWorkspace, Workspace};

use super::{
    Io, NEW_CLAUDE, NEW_CODEX, Target, ask_which, initial_text, path_line, rows, submit, target,
};
use crate::DiagramSettings;
use crate::actions::DiagramToast;
use crate::chat_send::{NOT_SHARED_MESSAGE, send_with, shared_with_agents};
use crate::store::artifacts::describe_with;
use crate::store::disk::canvas_path;
use crate::store::{ActiveDiagram, DiagramStore};
use crate::view::{DiagramView, ViewRow};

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

// The send through the app's own entry and the real pick and prompt, with the work store and the
// diagram store real and the chats faked.

fn seed(root: &Path, diagram: &Diagram, hidden: bool) -> PathBuf {
    let toml = |id: &str, goal: &str| {
        format!(
            "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"pr-ship\"\nstatus = \"open\"\n\
             created = 2020-01-01T10:00:00Z\n"
        )
    };
    let write = |path: &Path, text: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let project = layout::project_dir(root, "invoicing");
    write(
        &layout::project_file(&project),
        "schema = 1\ntitle = \"Invoicing\"\nrepositories = [\"invoicing\"]\n",
    );
    write(&layout::task_file(&project), &toml("g1", "Invoicing"));
    let task = layout::child_dir(&project, "backfill");
    write(&layout::task_file(&task), &toml("l1", "Backfill"));
    write(&canvas_path(&task, "flow"), &render(diagram));
    if hidden {
        write(
            &task.join("artifacts.toml"),
            "schema = 1\n\n[[artifact]]\npath = \"diagrams/flow.canvas\"\ndescription = \"\"\n\
             visibility = \"human-only\"\n",
        );
    }
    task
}

struct Open<'a> {
    workspace: Entity<Workspace>,
    store: Entity<DiagramStore>,
    work: Entity<WorkStore>,
    task: PathBuf,
    cx: &'a mut VisualTestContext,
}

/// A window with the diagram `flow` of the task `l1` open and active, `hidden` or shared.
async fn open<'a>(
    cx: &'a mut TestAppContext,
    temp: &TempDir,
    diagram: &Diagram,
    hidden: bool,
) -> Open<'a> {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DiagramSettings::register(cx);
        WorkSettings::register(cx);
        editor::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let diagram = content.diagram.get_or_insert_default();
                diagram.enabled = Some(true);
                diagram.freeform = Some(true);
                content.work.get_or_insert_default().enabled = Some(true);
                // The pick and the prompt stay modals, which Escape closes.
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(Vec::new());
                content.project_repository.get_or_insert_default().enabled = Some(false);
            });
        });
        app_state
    });
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root, diagram, hidden);
    // The work store reads and writes on real threads; awaiting its writes parks until they land.
    cx.executor().allow_parking();
    let dirs = WorkDirs::for_test(root);
    let fs = Arc::new(RealFs::new(None, cx.executor()));
    let work = cx.new(|cx| WorkStore::new(fs, dirs, cx));
    // Describing the diagram waits for the first load of the work store.
    cx.update(|cx| {
        describe_with(
            &work,
            WorkContext::at_keyboard(PersonAtKeyboard::for_test()),
            "l1",
            "flow",
            2,
            cx,
        )
    })
    .await
    .unwrap();
    let store = cx.update(|cx| {
        let store = DiagramStore::install(app_state.fs.clone(), cx);
        store.update(cx, |store, _| {
            store.set_state_dir(temp.path().join("state"))
        });
        store
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    workspace.update_in(cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    let view = cx.update(|_, cx| {
        DiagramView::from_row(
            &ViewRow::new("l1", "flow"),
            Some(task.clone()),
            store.clone(),
            gpui::WeakEntity::new_invalid(),
            cx,
        )
        .unwrap()
    });
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(view), None, false, window, cx)
    });
    store.update(cx, |store, _| {
        store.set_active(Some(ActiveDiagram {
            task_id: "l1".to_string(),
            task_dir: task.clone(),
            slug: "flow".to_string(),
        }))
    });
    cx.run_until_parked();
    Open {
        workspace,
        store,
        work,
        task,
        cx,
    }
}

fn sketch() -> Diagram {
    Diagram::new_freeform("Flow", Direction::Right)
}

fn review() -> Diagram {
    Diagram {
        bongos: Some(DiagramMeta {
            kind: Some(DiagramKind::Review),
            ..DiagramMeta::default()
        }),
        ..Diagram::default()
    }
}

fn modal_open(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> bool {
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.has_active_modal(window, cx)
    })
}

/// Presses the key bound to the action `name` (`menu::Cancel` is Escape, `menu::Confirm` is RET).
fn press(name: &str, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let action = cx.build_action(name, None).unwrap();
        window.dispatch_action(action, cx);
    });
    cx.run_until_parked();
}

fn send_now(open: &mut Open<'_>) -> Option<&'static str> {
    let (store, work) = (open.store.clone(), open.work.clone());
    open.workspace.update_in(open.cx, |workspace, window, cx| {
        send_with(workspace, Some(store), Some(work), window, cx)
    })
}

#[gpui::test]
async fn escape_at_the_pick_or_at_the_prompt_sends_nothing(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let mut open = open(cx, &temp, &sketch(), false).await;
    let (starts, sends) = (Starts::default(), Sends::default());
    let active = open
        .store
        .read_with(open.cx, |store, _| store.active().cloned().unwrap());
    let ask = |open: &mut Open<'_>| {
        let io = fake(&starts, &sends, went_through());
        let active = active.clone();
        open.workspace.update_in(open.cx, |workspace, window, cx| {
            ask_which(workspace, &active, io, window, cx)
        })
    };

    assert!(ask(&mut open), "the handoff takes a shared sketch");
    open.cx.run_until_parked();
    assert!(modal_open(&open.workspace, open.cx), "the pick is open");
    press("menu::Cancel", open.cx);
    assert!(!modal_open(&open.workspace, open.cx));

    assert!(ask(&mut open));
    open.cx.run_until_parked();
    press("menu::Confirm", open.cx);
    assert!(
        modal_open(&open.workspace, open.cx),
        "the prompt for the message is open"
    );
    press("menu::Cancel", open.cx);
    assert!(!modal_open(&open.workspace, open.cx));

    assert!(starts.lock().unwrap().is_empty() && sends.lock().unwrap().is_empty());
    assert!(!toasted(&open.workspace, open.cx));
}

#[gpui::test]
async fn a_human_only_sketch_is_refused_before_any_pick(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let mut open = open(cx, &temp, &sketch(), true).await;
    let freeform = open.store.read_with(open.cx, |store, _| {
        store
            .diagram(&open.task, "flow")
            .is_some_and(|diagram| diagram.is_freeform())
    });
    assert!(freeform);

    let refused = send_now(&mut open);

    assert_eq!(refused, Some(NOT_SHARED_MESSAGE));
    assert!(toasted(&open.workspace, open.cx));
    assert!(
        !modal_open(&open.workspace, open.cx),
        "no pick: nothing can be started or sent"
    );
}

#[gpui::test]
async fn a_review_diagram_keeps_the_send_of_reviews_and_a_sketch_gets_the_handoff(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let mut open = open(cx, &temp, &review(), false).await;
    let started = Rc::new(Cell::new(false));
    open.cx.update(|_, cx| {
        let started = started.clone();
        cx.on_action(move |_: &NewReview, _| started.set(true));
    });

    let stopped = send_now(&mut open);
    open.cx.run_until_parked();

    assert_eq!(stopped, None);
    assert!(started.get(), "with no running chat a review starts one");
    assert!(
        !modal_open(&open.workspace, open.cx),
        "a review diagram is not handed a pick of the handoff"
    );
    assert!(!toasted(&open.workspace, open.cx));
}

#[gpui::test]
async fn a_shared_sketch_goes_to_the_handoff_pick_not_to_the_send_of_reviews(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let mut open = open(cx, &temp, &sketch(), false).await;
    let started = Rc::new(Cell::new(false));
    open.cx.update(|_, cx| {
        let started = started.clone();
        cx.on_action(move |_: &NewReview, _| started.set(true));
    });

    assert_eq!(send_now(&mut open), None);
    open.cx.run_until_parked();

    assert!(modal_open(&open.workspace, open.cx), "the handoff's pick");
    assert!(!started.get());
    press("menu::Cancel", open.cx);
    assert!(!modal_open(&open.workspace, open.cx));
}
