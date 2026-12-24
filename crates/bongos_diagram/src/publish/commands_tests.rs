//! The production ports of the publish commands and their wiring, on a workspace driven by the
//! test executor: real files in a temporary directory, the global work store, a fake skill runner,
//! and no process, chat or browser started.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use bongos_diagram_model::{Diagram, DiagramMeta, Node, NodeType, Published, render};
use bongos_diagram_share::result::UrlPolicy;
use bongos_diagram_share::snapshot::SharedSnapshot;
use bongos_diagram_share::summary::SummaryMode;
use bongos_review_model::clock::FakeClock;
use bongos_work::{WorkDirs, WorkSettings, WorkStore};
use bongos_work_model::commands::Context as WorkContext;
use bongos_work_model::{PersonAtKeyboard, layout};
use gpui::{
    App, BorrowAppContext as _, Entity, Focusable as _, Task, TestAppContext, VisualTestContext,
};
use project::Project;
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;
use workspace::{AppState, MinibufferRouting, MultiWorkspace, Workspace};

use super::AppPorts;
use crate::DiagramSettings;
use crate::publish::flow::{
    self, PublishEnv, PublishOutcome, PublishPorts, PublishTarget, StoreRecord,
};
use crate::publish::html_export::BuiltHtml;
use crate::publish::skill_run::RunGuard;
use crate::publish::skill_run::fake::FakeSkillRunner;
use crate::store::artifacts::describe_with;
use crate::store::disk::canvas_path;
use crate::store::edit::DiagramEdit;
use crate::store::{ActiveDiagram, DiagramStore};
use crate::view::{DiagramView, ViewRow};

const URL: &str = "https://claude.ai/public/artifacts/one";

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The task `l1` under `root`, with the diagram `flow` listed as `visibility`. Returns its folder.
fn seed(root: &Path, visibility: &str) -> PathBuf {
    let toml = |id: &str, goal: &str| {
        format!(
            "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"pr-ship\"\nstatus = \"open\"\n\
             created = 2020-01-01T10:00:00Z\n"
        )
    };
    let project = layout::project_dir(root, "invoicing");
    write(
        &layout::project_file(&project),
        "schema = 1\ntitle = \"Invoicing\"\nrepositories = [\"invoicing\"]\n",
    );
    write(&layout::task_file(&project), &toml("g1", "Invoicing"));
    let task = layout::child_dir(&project, "backfill");
    write(&layout::task_file(&task), &toml("l1", "Backfill"));
    let mut node = Node::new("a", NodeType::Text, 0, 0, 160, 60);
    node.text = Some("# Parse".to_string());
    let diagram = Diagram {
        nodes: vec![node],
        bongos: Some(DiagramMeta {
            title: Some("Flow".to_string()),
            ..DiagramMeta::default()
        }),
        ..Diagram::default()
    };
    write(&canvas_path(&task, "flow"), &render(&diagram));
    write(
        &task.join("artifacts.toml"),
        &format!(
            "schema = 1\n\n[[artifact]]\npath = \"diagrams/flow.canvas\"\ndescription = \"\"\n\
             visibility = \"{visibility}\"\n"
        ),
    );
    task
}

struct Open<'a> {
    workspace: Entity<Workspace>,
    view: Entity<DiagramView>,
    store: Entity<DiagramStore>,
    task: PathBuf,
    toasts: Rc<RefCell<Vec<String>>>,
    cx: &'a mut VisualTestContext,
}

/// A window with the diagram `flow` of the task `l1` open and active, listed as `visibility`, the
/// global work store loaded and `diagram.publish` on.
async fn open<'a>(cx: &'a mut TestAppContext, temp: &TempDir, visibility: &str) -> Open<'a> {
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root, visibility);
    // The work store reads and writes on real threads; awaiting its writes parks until they land.
    cx.executor().allow_parking();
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
                diagram.publish = Some(true);
                content.work.get_or_insert_default().enabled = Some(true);
                // The picks stay modals, which Escape closes.
                content.minibuffer.get_or_insert_default().enabled_for = Some(Vec::new());
                content.project_repository.get_or_insert_default().enabled = Some(false);
            });
        });
        let fs = Arc::new(fs::RealFs::new(None, cx.background_executor().clone()));
        bongos_work::init(fs, WorkDirs::for_test(root), cx);
        app_state
    });
    let work = cx.update(|cx| WorkStore::global(cx)).unwrap();
    // Describing the diagram waits for the first load of the work store.
    cx.update(|cx| {
        describe_with(
            &work,
            WorkContext::at_keyboard(PersonAtKeyboard::for_test()),
            "l1",
            "flow",
            1,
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
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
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
            project.downgrade(),
            cx,
        )
        .unwrap()
    });
    view.update(cx, |view, _| view.set_work_store(Some(work)));
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx)
    });
    store.update(cx, |store, _| {
        store.set_active(Some(ActiveDiagram {
            task_id: "l1".to_string(),
            task_dir: task.clone(),
            slug: "flow".to_string(),
        }))
    });
    cx.run_until_parked();
    let toasts = Rc::new(RefCell::new(Vec::<String>::new()));
    cx.update(|_, cx| {
        let toasts = toasts.clone();
        cx.default_global::<MinibufferRouting>()
            .set_toast_hook(Some(Rc::new(move |toast, _, _| {
                toasts.borrow_mut().push(toast.message().to_string());
                false
            })));
    });
    Open {
        workspace,
        view,
        store,
        task,
        toasts,
        cx,
    }
}

impl Open<'_> {
    fn ports(&mut self, task_id: &str) -> Rc<AppPorts> {
        let (view, task_id) = (self.view.clone(), task_id.to_string());
        self.workspace.update_in(self.cx, |_, window, cx| {
            Rc::new(AppPorts {
                workspace: cx.entity().downgrade(),
                window: window.window_handle(),
                view,
                task_id,
                slug: "flow".to_string(),
            })
        })
    }

    fn modal_open(&mut self) -> bool {
        self.workspace.update_in(self.cx, |workspace, window, cx| {
            workspace.has_active_modal(window, cx)
        })
    }

    /// Presses the key bound to `name` (`menu::Cancel` is Escape, `menu::Confirm` is RET).
    fn press(&mut self, name: &str) {
        self.cx.update(|window, cx| {
            let action = cx.build_action(name, None).unwrap();
            window.dispatch_action(action, cx);
        });
        self.cx.run_until_parked();
    }

    /// Starts `ask` from a task, as the flows do (outside any window update), and returns where
    /// its answer lands.
    fn ask<T: 'static>(
        &mut self,
        ask: impl FnOnce(&mut App) -> Task<T> + 'static,
    ) -> Rc<RefCell<Option<T>>> {
        let answer: Rc<RefCell<Option<T>>> = Rc::default();
        let kept = answer.clone();
        self.cx
            .spawn(move |cx| async move {
                let task = cx.update(ask);
                *kept.borrow_mut() = Some(task.await);
            })
            .detach();
        self.cx.run_until_parked();
        answer
    }

    fn published(&self) -> Option<Published> {
        let text = std::fs::read_to_string(canvas_path(&self.task, "flow")).unwrap();
        let diagram = bongos_diagram_model::parse("test", &text).unwrap();
        diagram.bongos.and_then(|meta| meta.published)
    }

    fn set_record(&mut self, url: &str) {
        let published = Published {
            url: Some(url.to_string()),
            at: Some("2026-12-10T12:00:00Z".to_string()),
            task: Some("l1".to_string()),
            slug: Some("flow".to_string()),
            ..Published::default()
        };
        let task = self.task.clone();
        let write = self.store.update(self.cx, |store, cx| {
            store.edit_once(
                &task,
                "flow",
                vec![DiagramEdit::SetPublished(Some(published))],
                cx,
            )
        });
        self.cx.run_until_parked();
        self.cx.foreground_executor().block_on(write).unwrap();
        self.cx.run_until_parked();
    }

    fn run_command(
        &mut self,
        command: fn(&mut Workspace, &mut gpui::Window, &mut gpui::Context<Workspace>),
    ) {
        self.workspace.update_in(self.cx, |workspace, window, cx| {
            command(workspace, window, cx)
        });
        self.cx.run_until_parked();
    }
}

#[gpui::test]
async fn app_ports_toast_copy_open_and_read_a_shared_diagram(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let mut open = open(cx, &temp, "shared").await;
    let ports = open.ports("l1");

    open.cx
        .update(|_, cx| ports.message("hello".to_string(), cx));
    open.cx.run_until_parked();
    assert_eq!(*open.toasts.borrow(), ["hello"]);

    open.cx.update(|_, cx| ports.copy(URL.to_string(), cx));
    let copied = open
        .cx
        .update(|_, cx| cx.read_from_clipboard())
        .and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some(URL));

    assert_eq!(open.cx.opened_url(), None);
    open.cx.update(|_, cx| ports.open_url(URL, cx));
    assert_eq!(open.cx.opened_url().as_deref(), Some(URL));

    assert!(!open.cx.update(|_, cx| ports.human_only(cx)));
    // A task the work store does not know cannot be told shared: it counts as human-only.
    let unknown = open.ports("nope");
    assert!(open.cx.update(|_, cx| unknown.human_only(cx)));
}

#[gpui::test]
async fn app_ports_read_a_human_only_diagram(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let mut open = open(cx, &temp, "human-only").await;
    let ports = open.ports("l1");
    assert!(open.cx.update(|_, cx| ports.human_only(cx)));
}

#[gpui::test]
async fn app_ports_confirm_goes_on_only_for_the_publish_row(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let mut open = open(cx, &temp, "shared").await;
    let ports = open.ports("l1");
    let mode = || SummaryMode::Publish { update: None };

    let asked = {
        let ports = ports.clone();
        open.ask(move |cx| ports.confirm("summary".to_string(), mode(), cx))
    };
    assert!(open.modal_open());
    open.press("menu::SelectNext");
    open.press("menu::Confirm");
    assert_eq!(*asked.borrow(), Some(true));

    // Cancel is the first row.
    let asked = {
        let ports = ports.clone();
        open.ask(move |cx| ports.confirm("summary".to_string(), mode(), cx))
    };
    open.press("menu::Confirm");
    assert_eq!(*asked.borrow(), Some(false));

    // Escape drops the continuation, which reads as Cancel.
    let asked = open.ask(move |cx| ports.confirm("summary".to_string(), mode(), cx));
    assert!(open.modal_open());
    open.press("menu::Cancel");
    assert!(!open.modal_open());
    assert_eq!(*asked.borrow(), Some(false));
}

#[gpui::test]
async fn app_ports_choose_delete_deletes_only_for_the_delete_row(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let mut open = open(cx, &temp, "shared").await;
    let ports = open.ports("l1");
    let ask = |open: &mut Open<'_>| {
        let ports = ports.clone();
        open.ask(move |cx| ports.choose_delete("Flow".to_string(), URL.to_string(), cx))
    };

    let asked = ask(&mut open);
    assert!(open.modal_open());
    open.press("menu::Confirm");
    assert_eq!(*asked.borrow(), Some(true), "Delete is the first row");

    let asked = ask(&mut open);
    open.press("menu::SelectNext");
    open.press("menu::Confirm");
    assert_eq!(*asked.borrow(), Some(false), "Keep it live");

    let asked = ask(&mut open);
    open.press("menu::Cancel");
    assert!(!open.modal_open());
    assert_eq!(*asked.borrow(), Some(false), "Escape keeps it live");
}

/// The app's ports with a page built without a repository probe.
struct BuiltPorts(Rc<AppPorts>);

impl PublishPorts for BuiltPorts {
    fn human_only(&self, cx: &App) -> bool {
        self.0.human_only(cx)
    }

    fn build(&self, _cx: &mut App) -> Task<Result<BuiltHtml, String>> {
        Task::ready(Ok(BuiltHtml {
            html: "<!DOCTYPE html><title>Flow</title>".to_string(),
            snapshot: SharedSnapshot {
                title: "Flow".to_string(),
                ..SharedSnapshot::default()
            },
            permalinks_asked: false,
        }))
    }

    fn confirm(&self, summary: String, mode: SummaryMode, cx: &mut App) -> Task<bool> {
        self.0.confirm(summary, mode, cx)
    }

    fn message(&self, text: String, cx: &mut App) {
        self.0.message(text, cx)
    }

    fn copy(&self, text: String, cx: &mut App) {
        self.0.copy(text, cx)
    }

    fn choose_delete(&self, title: String, url: String, cx: &mut App) -> Task<bool> {
        self.0.choose_delete(title, url, cx)
    }

    fn open_url(&self, url: &str, cx: &mut App) {
        self.0.open_url(url, cx)
    }
}

#[gpui::test]
async fn escape_at_the_publish_confirmation_releases_the_publish_guard(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let mut open = open(cx, &temp, "shared").await;
    let ports = open.ports("l1");
    let runner = Rc::new(FakeSkillRunner::default());
    let target = PublishTarget {
        task_dir: open.task.clone(),
        task_id: "l1".to_string(),
        slug: "flow".to_string(),
        title: "Flow".to_string(),
    };
    let env = PublishEnv {
        ports: Rc::new(BuiltPorts(ports)),
        record: Rc::new(StoreRecord {
            store: open.store.clone(),
            task_dir: open.task.clone(),
            slug: "flow".to_string(),
        }),
        runner: runner.clone(),
        clock: Arc::new(FakeClock::at_unix_seconds(1_000_000)),
        timeout: Duration::from_secs(600),
        policy: UrlPolicy::default(),
    };
    let outcome = open.ask(move |cx| flow::publish(target, env, cx));
    assert!(open.modal_open(), "the confirmation is up");
    assert!(
        RunGuard::acquire_publish(&open.task, "flow").is_none(),
        "the publish holds its place while it asks"
    );

    open.press("menu::Cancel");
    assert_eq!(*outcome.borrow(), Some(PublishOutcome::Cancelled));
    assert!(
        RunGuard::acquire_publish(&open.task, "flow").is_some(),
        "the dismissed confirmation let go of the place"
    );
    assert!(runner.jobs.borrow().is_empty());
}

#[gpui::test]
async fn escape_at_the_confirmation_makes_the_diagram_tab_active_again(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let mut open = open(cx, &temp, "shared").await;
    let ports = open.ports("l1");
    let view_id = open.view.entity_id();
    let active_id = |open: &mut Open<'_>| {
        open.workspace.update_in(open.cx, |workspace, _, cx| {
            workspace.active_item(cx).map(|item| item.item_id())
        })
    };
    assert_eq!(active_id(&mut open), Some(view_id));

    let asked = open.ask(move |cx| {
        ports.confirm(
            "summary".to_string(),
            SummaryMode::Publish { update: None },
            cx,
        )
    });
    assert!(open.modal_open());
    assert_ne!(
        active_id(&mut open),
        Some(view_id),
        "the summary tab is shown while asking"
    );

    open.press("menu::Cancel");
    assert_eq!(*asked.borrow(), Some(false));
    assert_eq!(
        active_id(&mut open),
        Some(view_id),
        "Escape shows the diagram tab again"
    );
}

#[gpui::test]
async fn open_published_and_unpublish_act_on_the_diagram_tab(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let mut open = open(cx, &temp, "shared").await;

    // First use: no record.
    open.run_command(super::open_published);
    assert_eq!(*open.toasts.borrow(), ["Flow is not published"]);
    assert_eq!(open.cx.opened_url(), None);
    open.run_command(super::unpublish);
    assert!(!open.modal_open(), "nothing is asked");
    assert_eq!(
        *open.toasts.borrow(),
        ["Flow is not published", "Flow is not published"]
    );

    open.set_record(URL);
    open.run_command(super::open_published);
    assert_eq!(open.cx.opened_url().as_deref(), Some(URL));

    // Unpublish clears the record, then asks; keeping the page live runs nothing.
    open.run_command(super::unpublish);
    assert!(open.modal_open(), "delete or keep is asked");
    assert_eq!(open.published(), None, "the record is cleared first");
    open.press("menu::SelectNext");
    open.press("menu::Confirm");
    assert!(!open.modal_open());
    assert_eq!(open.published(), None);
    let last = open.toasts.borrow().last().cloned().unwrap_or_default();
    assert_eq!(
        last,
        format!("Unpublished Flow; {URL} stays live (unlinked)")
    );
    assert!(!open.task.join("exports").exists(), "no job is written");
}
