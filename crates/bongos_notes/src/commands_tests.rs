//! Tests of `notes: new`, `notes: add link` and `notes: open default` in a window with a Work
//! store over a temporary tree: the files they write, the echoes, what opens, and how a title
//! fetched from the Notion bridge meets what the user types.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ::fs::RealFs;
use bongos_emacs_model::prefix_arg::PrefixArg;
use bongos_minibuffer::SessionView;
use bongos_notes_model::{LinkKind, NoteLink};
use bongos_work::model::PersonAtKeyboard;
use bongos_work::model::commands::{self, Context as WorkContext};
use bongos_work::{Focus, WorkDirs, WorkStore};
use editor::Editor;
use futures::channel::oneshot;
use gpui::{
    App, AppContext as _, BorrowAppContext as _, ClipboardItem, Entity, Focusable as _, Task,
    TestAppContext, VisualTestContext, Window,
};
use project::Project;
use settings::SettingsStore;
use tempfile::TempDir;
use workspace::{AppState, MinibufferRouting, MultiWorkspace, Workspace};
use zed_actions::minibuffer;

use crate::commands::{
    DEFAULT_HOST, FETCH_FAILED_STATUS, FETCHING_STATUS, SCOPE_HOST, TITLE_HOST, URL_HOST,
    new_with_prefix, no_default_message,
};
use crate::notes;
use crate::notion::{FakeNotionBridge, NotionBridge, set_notion_bridge};
use crate::scope::Scope;

const NOTION_URL: &str = "https://www.notion.so/acme/Spec-0123456789abcdef";

fn task_toml(id: &str, goal: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"pr-ship\"\nstatus = \"open\"\n\
         created = 2020-01-01T10:00:00Z\n"
    )
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

struct Scene {
    workspace: Entity<Workspace>,
    store: Entity<WorkStore>,
    messages: Rc<RefCell<Vec<String>>>,
    project_dir: PathBuf,
    leaf_dir: PathBuf,
    cx: VisualTestContext,
    _temp: TempDir,
}

/// A project `invoicing` (top group `g1`) with the leaf `backfill` (`l1`), focused, in a window
/// whose notes commands are on.
async fn scene(cx: &mut TestAppContext) -> Scene {
    cx.executor().allow_parking();
    let temp = TempDir::new().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap().join("work");
    let project_dir = bongos_work_model::layout::project_dir(&root, "invoicing");
    write(
        &bongos_work_model::layout::project_file(&project_dir),
        "schema = 1\ntitle = \"Invoicing\"\n",
    );
    write(
        &bongos_work_model::layout::task_file(&project_dir),
        &task_toml("g1", "Invoicing"),
    );
    let leaf_dir = bongos_work_model::layout::child_dir(&project_dir, "backfill");
    write(
        &bongos_work_model::layout::task_file(&leaf_dir),
        &task_toml("l1", "Backfill"),
    );

    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_emacs::init(cx);
        bongos_minibuffer::init(cx);
        crate::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store
                .set_user_settings(
                    r#"{
                        "notes": { "enabled": true },
                        "work": { "enabled": true },
                        "project_repository": { "enabled": false }
                    }"#,
                    cx,
                )
                .result()
                .unwrap();
        });
        app_state
    });
    let real_fs = Arc::new(RealFs::new(None, cx.executor()));
    let store = cx.update(|cx| {
        bongos_work::init(real_fs, WorkDirs::for_test(root), cx);
        cx.default_global::<MinibufferRouting>().set_routes(
            [TITLE_HOST, URL_HOST, SCOPE_HOST, DEFAULT_HOST]
                .map(str::to_string)
                .to_vec(),
        );
        WorkStore::global(cx).unwrap()
    });
    let messages = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let messages = messages.clone();
        cx.default_global::<MinibufferRouting>()
            .set_message_hook(Some(Rc::new(move |_, _, text, _| {
                messages.borrow_mut().push(text.to_string());
                true
            })));
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        crate::register(workspace);
        window.focus(&workspace.focus_handle(cx), cx);
    });
    wait_until(&mut cx, "the first load", |cx| {
        store.read_with(cx, |store, _| store.snapshot().is_some())
    })
    .await;
    cx.update(|_, cx| {
        let focus = Focus::global(cx).expect("the focus exists");
        focus.update(cx, |focus, cx| focus.set(Some("l1".to_string()), cx));
    });
    Scene {
        workspace,
        store,
        messages,
        project_dir,
        leaf_dir,
        cx,
        _temp: temp,
    }
}

async fn wait_until(
    cx: &mut VisualTestContext,
    what: &str,
    check: impl Fn(&mut VisualTestContext) -> bool,
) {
    for _ in 0..1200 {
        cx.run_until_parked();
        if check(cx) {
            return;
        }
        cx.executor().timer(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

impl Scene {
    fn messages(&self) -> Vec<String> {
        self.messages.borrow().clone()
    }

    async fn wait_message(&mut self, text: &str) {
        let messages = self.messages.clone();
        wait_until(&mut self.cx, text, move |_| {
            messages.borrow().iter().any(|message| message == text)
        })
        .await;
    }

    /// Waits until `count` links have been announced as added.
    async fn wait_added(&mut self, count: usize) {
        let messages = self.messages.clone();
        wait_until(&mut self.cx, "the link to be added", move |_| {
            messages
                .borrow()
                .iter()
                .filter(|message| message.starts_with("Added "))
                .count()
                == count
        })
        .await;
    }

    fn view(&mut self) -> Option<Entity<SessionView>> {
        self.workspace.read_with(&self.cx, |workspace, cx| {
            workspace.active_modal::<SessionView>(cx)
        })
    }

    async fn wait_prompt(&mut self, prompt: &str) -> Entity<SessionView> {
        let workspace = self.workspace.clone();
        wait_until(&mut self.cx, prompt, move |cx| {
            workspace.read_with(cx, |workspace, cx| {
                workspace.active_modal::<SessionView>(cx).is_some()
            })
        })
        .await;
        self.view().expect("the prompt is open")
    }

    async fn wait_status(&mut self, expected: &str) {
        let workspace = self.workspace.clone();
        wait_until(&mut self.cx, expected, move |cx| {
            workspace.read_with(cx, |workspace, cx| {
                workspace
                    .active_modal::<SessionView>(cx)
                    .is_some_and(|view| view.read(cx).status() == expected)
            })
        })
        .await;
    }

    fn status(&mut self) -> String {
        let view = self.view().expect("a prompt is open");
        view.read_with(&self.cx, |view, _| view.status().to_string())
    }

    /// Types `text` (when there is some) in the open prompt and confirms it.
    fn answer(&mut self, text: &str) {
        if !text.is_empty() {
            self.cx.simulate_input(text);
        }
        self.cx.run_until_parked();
        self.cx.dispatch_action(minibuffer::Confirm);
        self.cx.run_until_parked();
    }

    fn clipboard(&mut self, text: &str) {
        let item = ClipboardItem::new_string(text.to_string());
        self.cx.update(|_, cx| cx.write_to_clipboard(item));
    }

    async fn wait_open(&mut self, path: &Path) {
        let workspace = self.workspace.clone();
        let path = path.to_path_buf();
        wait_until(&mut self.cx, "the note to open", move |cx| {
            workspace.read_with(cx, |workspace, cx| {
                let Some(item) = workspace.active_item(cx) else {
                    return false;
                };
                item.downcast::<Editor>().is_some()
                    && item
                        .project_path(cx)
                        .and_then(|project_path| {
                            workspace
                                .project()
                                .read(cx)
                                .absolute_path(&project_path, cx)
                        })
                        .is_some_and(|opened| opened == path)
            })
        })
        .await;
    }

    fn links(&self, dir: &Path) -> Vec<NoteLink> {
        let mut names: Vec<PathBuf> = fs::read_dir(dir.join("notes"))
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.to_string_lossy().ends_with(".link.toml"))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
            .iter()
            .map(|path| NoteLink::parse(&fs::read_to_string(path).unwrap()).unwrap())
            .collect()
    }

    /// Runs `notes: add link` and answers the url prompt; leaves the title prompt open.
    async fn start_link(&mut self, url: &str) {
        self.cx.dispatch_action(notes::AddLink);
        self.wait_prompt("Link URL: ").await;
        self.answer(url);
        self.wait_prompt("Link title: ").await;
    }
}

fn keyboard() -> WorkContext {
    WorkContext::at_keyboard(PersonAtKeyboard::for_test())
}

#[gpui::test]
async fn the_first_note_is_the_default_and_the_second_is_its_own_file(cx: &mut TestAppContext) {
    let mut scene = scene(cx).await;
    scene.cx.dispatch_action(notes::New);
    scene.wait_prompt("Note title: ").await;
    scene.answer("Backfill plan");
    scene.wait_message("Created task.md (default note)").await;
    let first = scene.leaf_dir.join("notes/task.md");
    scene.wait_open(&first).await;
    assert_eq!(fs::read_to_string(&first).unwrap(), "# Backfill plan\n\n");

    scene.cx.dispatch_action(notes::New);
    scene.wait_prompt("Note title: ").await;
    scene.answer("Second idea");
    scene.wait_message("Created second-idea.md").await;
    let second = scene.leaf_dir.join("notes/second-idea.md");
    scene.wait_open(&second).await;
    assert_eq!(fs::read_to_string(&second).unwrap(), "# Second idea\n\n");
    assert!(
        !scene
            .messages()
            .iter()
            .any(|message| message == "Created second-idea.md (default note)")
    );
}

#[gpui::test]
async fn c_u_creates_the_project_note(cx: &mut TestAppContext) {
    let mut scene = scene(cx).await;
    scene
        .workspace
        .update_in(&mut scene.cx, |workspace, window, cx| {
            new_with_prefix(workspace, Some(PrefixArg::universal()), window, cx)
        });
    scene.wait_prompt("Note title: ").await;
    scene.answer("Invoicing overview");
    scene
        .wait_message("Created project.md (default note)")
        .await;
    let path = scene.project_dir.join("notes/project.md");
    scene.wait_open(&path).await;
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "# Invoicing overview\n\n"
    );
    assert!(!scene.leaf_dir.join("notes").exists());
}

#[gpui::test]
async fn a_new_note_is_an_artifact_before_any_watcher_event(cx: &mut TestAppContext) {
    let mut scene = scene(cx).await;
    scene.cx.dispatch_action(notes::New);
    scene.wait_prompt("Note title: ").await;
    scene.answer("Backfill plan");
    scene.wait_message("Created task.md (default note)").await;

    let hidden = scene.store.update(&mut scene.cx, |store, cx| {
        store.write(
            keyboard(),
            |tree, context| commands::artifact_hide(tree, context, "l1", "notes/task.md"),
            cx,
        )
    });
    hidden.await.expect("the note is already an artifact");
}

#[gpui::test]
async fn adding_a_link_prefills_a_notion_clipboard_and_infers_the_kind(cx: &mut TestAppContext) {
    let mut scene = scene(cx).await;
    scene.clipboard(NOTION_URL);
    scene.cx.dispatch_action(notes::AddLink);
    scene.wait_prompt("Link URL: ").await;
    // The url is already in the input: confirming without typing answers it.
    scene.answer("");
    scene.wait_prompt("Link title: ").await;
    scene.answer("Spec");
    scene.wait_message("Added spec.link.toml").await;

    let links = scene.links(&scene.leaf_dir);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].url, NOTION_URL);
    assert_eq!(links[0].title, "Spec");
    assert_eq!(links[0].kind, Some(LinkKind::Page));
    assert!(!links[0].title_pending());
}

#[gpui::test]
async fn without_a_bridge_the_typed_title_is_saved(cx: &mut TestAppContext) {
    let mut scene = scene(cx).await;
    scene.clipboard("not a link");
    scene.start_link("https://example.com/a").await;
    assert_eq!(scene.status(), "");
    scene.answer("Example page");
    scene.wait_message("Added example-page.link.toml").await;
    let links = scene.links(&scene.leaf_dir);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].title, "Example page");
    assert_eq!(links[0].kind, Some(LinkKind::Link));

    // A url that is not http or https is refused and the prompt stays.
    scene.cx.dispatch_action(notes::AddLink);
    scene.wait_prompt("Link URL: ").await;
    scene.answer("ftp://example.com/file");
    assert!(scene.view().is_some(), "the url prompt stays open");
    assert_eq!(scene.links(&scene.leaf_dir).len(), 1);
}

/// A bridge whose title arrives when the test says so.
struct LateBridge {
    sender: Mutex<Option<oneshot::Sender<Result<String, String>>>>,
}

impl LateBridge {
    fn install(scene: &mut Scene) -> Arc<Self> {
        let bridge = Arc::new(Self {
            sender: Mutex::new(None),
        });
        let installed = bridge.clone();
        scene.cx.update(|_, cx| set_notion_bridge(installed, cx));
        bridge
    }

    fn deliver(&self, title: Result<&str, &str>) {
        let sender = self.sender.lock().unwrap().take().expect("a fetch started");
        sender
            .send(title.map(str::to_string).map_err(str::to_string))
            .unwrap();
    }
}

impl NotionBridge for LateBridge {
    fn has_token(&self, _: &App) -> bool {
        true
    }

    fn fetch_title(&self, _: &str, cx: &mut App) -> Task<anyhow::Result<String>> {
        let (sender, receiver) = oneshot::channel();
        *self.sender.lock().unwrap() = Some(sender);
        cx.background_spawn(async move {
            receiver
                .await?
                .map_err(|message: String| anyhow::anyhow!(message))
        })
    }

    fn pull(&self, _: &Path, _: &Path, _: &mut Window, _: &mut App) {}

    fn push(&self, _: &Path, _: &Path, _: &mut Window, _: &mut App) {}
}

#[gpui::test]
async fn a_bridge_title_fills_an_untouched_input_and_never_overwrites_typed_text(
    cx: &mut TestAppContext,
) {
    let mut scene = scene(cx).await;

    // Untouched: the fetched title is in the input and RET saves it.
    let fake = Arc::new(FakeNotionBridge::new());
    fake.set_has_token(true);
    fake.set_title(Ok("Fetched title".to_string()));
    let installed = fake.clone();
    scene.cx.update(|_, cx| set_notion_bridge(installed, cx));
    scene.start_link(NOTION_URL).await;
    scene.wait_status("").await;
    scene.answer("");
    scene.wait_message("Added fetched-title.link.toml").await;
    assert_eq!(scene.links(&scene.leaf_dir)[0].title, "Fetched title");

    // Typed first: the late result is ignored.
    let late = LateBridge::install(&mut scene);
    scene.start_link(NOTION_URL).await;
    assert_eq!(scene.status(), FETCHING_STATUS);
    scene.cx.simulate_input("Mine");
    scene.cx.run_until_parked();
    late.deliver(Ok("Theirs"));
    scene.wait_status("").await;
    scene.answer("");
    scene.wait_message("Added mine.link.toml").await;
    assert!(
        scene
            .links(&scene.leaf_dir)
            .iter()
            .any(|link| link.title == "Mine")
    );
    assert!(
        !scene
            .links(&scene.leaf_dir)
            .iter()
            .any(|link| link.title == "Theirs")
    );

    // Confirmed empty before the result: the url is the title until the result replaces it.
    let late = LateBridge::install(&mut scene);
    scene.start_link(NOTION_URL).await;
    scene.answer("");
    scene.wait_added(3).await;
    late.deliver(Ok("Late title"));
    let dir = scene.leaf_dir.clone();
    let before = scene.links(&dir).len();
    wait_until(&mut scene.cx, "the title to arrive", |_| {
        let mut titles = Vec::new();
        if let Ok(entries) = fs::read_dir(dir.join("notes")) {
            for entry in entries.flatten() {
                if let Ok(text) = fs::read_to_string(entry.path()) {
                    if let Ok(link) = NoteLink::parse(&text) {
                        titles.push(link.title);
                    }
                }
            }
        }
        titles.iter().any(|title| title == "Late title")
    })
    .await;
    let links = scene.links(&dir);
    assert_eq!(links.len(), before);
    assert!(links.iter().all(|link| !link.title_pending()));
}

#[gpui::test]
async fn a_failed_fetch_still_lets_the_record_be_written(cx: &mut TestAppContext) {
    let mut scene = scene(cx).await;
    let fake = Arc::new(FakeNotionBridge::new());
    fake.set_has_token(true);
    fake.set_title(Err("boom".to_string()));
    scene.cx.update(|_, cx| set_notion_bridge(fake, cx));
    scene.start_link(NOTION_URL).await;
    scene.wait_status(FETCH_FAILED_STATUS).await;
    scene.answer("Kept anyway");
    scene.wait_message("Added kept-anyway.link.toml").await;
    let links = scene.links(&scene.leaf_dir);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].title, "Kept anyway");
    assert_eq!(links[0].url, NOTION_URL);
}

#[gpui::test]
async fn open_default_with_none_echoes_the_hint(cx: &mut TestAppContext) {
    let mut scene = scene(cx).await;
    scene.cx.dispatch_action(notes::OpenDefault);
    scene.cx.run_until_parked();
    let scope = Scope {
        kind: crate::scope::ScopeKind::Task,
        directory: scene.leaf_dir.join("notes"),
        id: "l1".to_string(),
        title: "Backfill".to_string(),
        writable: true,
        archived: false,
    };
    assert_eq!(
        scene.messages(),
        vec![no_default_message(&scope)],
        "the hint names the scope"
    );
    assert_eq!(
        no_default_message(&scope),
        "Backfill has no default note; C-c n n creates one."
    );
}

#[gpui::test]
async fn a_new_note_never_takes_a_name_the_manifest_still_lists(cx: &mut TestAppContext) {
    let mut scene = scene(cx).await;
    write(
        &bongos_work_model::layout::artifacts_file(&scene.leaf_dir),
        "schema = 1\n\n[[artifact]]\npath = \"notes/task.md\"\ndescription = \"Old\"\n\
         visibility = \"shared\"\n",
    );
    let store = scene.store.clone();
    let leaf_dir = scene.leaf_dir.clone();
    wait_until(&mut scene.cx, "the manifest to load", move |cx| {
        store.read_with(cx, |store, _| {
            store
                .snapshot()
                .and_then(|tree| {
                    tree.task_by_dir(&leaf_dir)
                        .map(|task| task.artifacts.is_some())
                })
                .unwrap_or(false)
        })
    })
    .await;
    assert!(!scene.leaf_dir.join("notes/task.md").exists());
    scene.cx.dispatch_action(notes::New);
    scene.wait_prompt("Note title: ").await;
    scene.answer("Backfill plan");
    scene.wait_message("Created task-2.md (default note)").await;
    assert!(!scene.leaf_dir.join("notes/task.md").exists());
    assert!(scene.leaf_dir.join("notes/task-2.md").exists());
}

#[gpui::test]
async fn a_task_with_a_pending_change_refuses_a_new_note(cx: &mut TestAppContext) {
    let mut scene = scene(cx).await;
    let leaf_dir = scene.leaf_dir.clone();
    scene.store.update(&mut scene.cx, |store, cx| {
        let mut tree = (*store.snapshot().expect("a tree")).clone();
        let mut mark = |task: &mut bongos_work_model::store::Task| {
            if task.dir == leaf_dir {
                task.pending = Some(bongos_work_model::store::PendingMark {
                    change_id: "c1".to_string(),
                    label: "landing".to_string(),
                    reason: None,
                });
            }
        };
        for project in &mut tree.projects {
            project.task.walk_mut(&mut mark);
        }
        store.publish_for_test(Arc::new(tree), cx);
    });
    scene.cx.dispatch_action(notes::New);
    scene.wait_message(crate::commands::PENDING_MESSAGE).await;
    assert!(!scene.leaf_dir.join("notes").exists());
}

impl Scene {
    fn new_note_for(&mut self, owner: &str) {
        let workspace = self.workspace.clone();
        self.cx.update(|window, cx| {
            crate::commands::new_note_for(owner, &workspace, window, cx);
        });
    }
}

#[gpui::test]
async fn a_note_for_an_explicit_task_lands_in_that_task(cx: &mut TestAppContext) {
    let mut scene = scene(cx).await;
    // The focus is the leaf `l1`; the note is asked for the project's top group `g1`.
    scene.new_note_for("g1");
    scene.wait_prompt("Note title: ").await;
    scene.answer("Invoicing overview");
    scene
        .wait_message("Created project.md (default note)")
        .await;
    let path = scene.project_dir.join("notes/project.md");
    scene.wait_open(&path).await;
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "# Invoicing overview\n\n"
    );
    assert!(!scene.leaf_dir.join("notes").exists());

    scene.new_note_for("l1");
    scene.wait_prompt("Note title: ").await;
    scene.answer("Backfill plan");
    scene.wait_message("Created task.md (default note)").await;
    assert!(scene.leaf_dir.join("notes/task.md").exists());
}

#[gpui::test]
async fn a_pending_explicit_task_echoes_the_message_and_opens_no_prompt(cx: &mut TestAppContext) {
    let mut scene = scene(cx).await;
    let leaf_dir = scene.leaf_dir.clone();
    scene.store.update(&mut scene.cx, |store, cx| {
        let mut tree = (*store.snapshot().expect("a tree")).clone();
        let mut mark = |task: &mut bongos_work_model::store::Task| {
            if task.dir == leaf_dir {
                task.pending = Some(bongos_work_model::store::PendingMark {
                    change_id: "c1".to_string(),
                    label: "landing".to_string(),
                    reason: None,
                });
            }
        };
        for project in &mut tree.projects {
            project.task.walk_mut(&mut mark);
        }
        store.publish_for_test(Arc::new(tree), cx);
    });
    scene.new_note_for("l1");
    scene.wait_message(crate::commands::PENDING_MESSAGE).await;
    assert!(scene.view().is_none());
    assert!(!scene.leaf_dir.join("notes").exists());
}

#[gpui::test]
async fn open_note_opens_the_file_in_the_workspace(cx: &mut TestAppContext) {
    let mut scene = scene(cx).await;
    let path = scene.leaf_dir.join("notes/idea.md");
    write(&path, "# Idea\n\n");
    let workspace = scene.workspace.clone();
    let opened = path.clone();
    scene.cx.update(|window, cx| {
        crate::open::open_note(opened, &workspace, window, cx);
    });
    scene.wait_open(&path).await;
}

#[test]
fn only_http_and_https_urls_are_openable() {
    use crate::commands::is_openable_url;
    assert!(is_openable_url("https://example.com/a"));
    assert!(is_openable_url(" http://example.com "));
    assert!(!is_openable_url("file:///etc/passwd"));
    assert!(!is_openable_url("javascript:alert(1)"));
    assert!(!is_openable_url("ssh://host/repo"));
}
