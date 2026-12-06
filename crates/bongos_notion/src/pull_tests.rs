//! Tests of pulling a Notion page into a note: the files a pull writes and the order it writes
//! them in, what a failed request leaves behind, the refusals, and the bridge the notes list
//! uses. They run against the fake Notion and a Work store over a temporary tree; nothing reaches
//! the network or a real token, and the time a pull records is pinned.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ::fs::RealFs;
use bongos_minibuffer::SessionView;
use bongos_notes::{NotionBridge, docs_home_is_git, notes, notion_bridge};
use bongos_notes_model::NoteLink;
use bongos_notion_model::fake::FakeNotion;
use bongos_notion_model::snapshot::{pending_path, sidecar_path};
use bongos_notion_model::{
    ApiError, BlockId, BlockKind, ChildrenPage, NewBlock, NotionApi, PageId, RichText, Snapshot,
    SnapshotPaths, has_local_edits, local_hash, render,
};
use bongos_work::{Focus, WorkDirs, WorkStore};
use bongos_work_model::Visibility;
use bongos_work_model::artifacts::read_task_artifacts;
use bongos_work_model::layout;
use editor::Editor;
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use gpui::{BorrowAppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use project::Project;
use settings::SettingsStore;
use tempfile::TempDir;
use workspace::{AppState, MinibufferRouting, MultiWorkspace, Workspace};
use zed_actions::minibuffer;

use crate::actions::OFF_MESSAGE;
use crate::actions_tests::dispatch;
use crate::bridge::NotionBridgeImpl;
use crate::errors::api_message;
use crate::pull::{self, DATABASE_MESSAGE, Mode, Plan};
use crate::sync::NotionSync;
use crate::token::Token;
use crate::token_tests::FakeCredentials;
use crate::{install_client_factory, install_credentials_provider, install_env};

const TOKEN: &str = "secret_pull_test_token";
const PULLED_AT: &str = "2026-01-02T03:04:05Z";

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

fn paragraph(text: &str) -> NewBlock {
    let mut block = NewBlock::new(BlockKind::Paragraph);
    block.rich_text = vec![RichText::plain(text)];
    block
}

/// A page titled `title` on the fake with one paragraph per entry of `texts`.
fn seed(fake: &FakeNotion, title: &str, texts: &[&str]) -> PageId {
    let page = fake.add_page(title);
    fake.add_blocks(
        &BlockId::from(&page),
        texts.iter().map(|text| paragraph(text)).collect(),
    );
    page
}

fn link_text(url: &str, title: &str, kind: &str, pending: bool) -> String {
    let pending = if pending {
        "title_pending = true\n"
    } else {
        ""
    };
    format!("schema = 1\nurl = \"{url}\"\ntitle = \"{title}\"\nkind = \"{kind}\"\n{pending}")
}

/// An `artifacts.toml` that shares `key` with a description.
fn shared_entry(key: &str, description: &str) -> String {
    format!(
        "schema = 1\n[[artifact]]\npath = \"{key}\"\ndescription = \"{description}\"\n\
         visibility = \"shared\"\n"
    )
}

/// A gate a fetch waits at: the first page request waits until the gate opens, and says when it
/// has started waiting.
#[derive(Clone)]
struct Gate {
    waiting: Arc<AtomicBool>,
    open: Arc<Mutex<Option<oneshot::Receiver<()>>>>,
}

impl Gate {
    /// A closed gate, and what opens it.
    fn new() -> (Self, oneshot::Sender<()>) {
        let (opener, open) = oneshot::channel();
        let gate = Self {
            waiting: Arc::new(AtomicBool::new(false)),
            open: Arc::new(Mutex::new(Some(open))),
        };
        (gate, opener)
    }

    fn waiting(&self) -> bool {
        self.waiting.load(Ordering::SeqCst)
    }
}

/// A Notion that answers like the fake, except that it fails the second page of any block's
/// children when `fail_second_page`, and holds the first page request at `gate` when there is one.
struct Wrapped {
    inner: FakeNotion,
    fail_second_page: bool,
    gate: Option<Gate>,
}

impl Wrapped {
    fn fails_second_page(inner: FakeNotion) -> Self {
        Self {
            inner,
            fail_second_page: true,
            gate: None,
        }
    }

    fn gated(inner: FakeNotion, gate: Gate) -> Self {
        Self {
            inner,
            fail_second_page: false,
            gate: Some(gate),
        }
    }
}

impl NotionApi for Wrapped {
    fn me(&self) -> BoxFuture<'static, Result<String, ApiError>> {
        self.inner.me()
    }

    fn page(&self, id: &PageId) -> BoxFuture<'static, Result<bongos_notion_model::Page, ApiError>> {
        let held = self.gate.as_ref().and_then(|gate| {
            let open = gate.open.lock().unwrap().take()?;
            Some((gate.waiting.clone(), open))
        });
        let Some((waiting, open)) = held else {
            return self.inner.page(id);
        };
        let (inner, id) = (self.inner.clone(), id.clone());
        async move {
            waiting.store(true, Ordering::SeqCst);
            open.await.ok();
            inner.page(&id).await
        }
        .boxed()
    }

    fn children(
        &self,
        id: &BlockId,
        cursor: Option<String>,
    ) -> BoxFuture<'static, Result<ChildrenPage, ApiError>> {
        if self.fail_second_page && cursor.is_some() {
            return futures::future::ready(Err(ApiError::Network("connection reset".into())))
                .boxed();
        }
        self.inner.children(id, cursor)
    }

    fn append(
        &self,
        parent: &BlockId,
        after: Option<&BlockId>,
        blocks: Vec<NewBlock>,
    ) -> BoxFuture<'static, Result<Vec<bongos_notion_model::Block>, ApiError>> {
        self.inner.append(parent, after, blocks)
    }

    fn update(
        &self,
        id: &BlockId,
        block: NewBlock,
    ) -> BoxFuture<'static, Result<bongos_notion_model::Block, ApiError>> {
        self.inner.update(id, block)
    }

    fn delete(&self, id: &BlockId) -> BoxFuture<'static, Result<(), ApiError>> {
        self.inner.delete(id)
    }

    fn set_title(&self, id: &PageId, title: &str) -> BoxFuture<'static, Result<(), ApiError>> {
        self.inner.set_title(id, title)
    }

    fn create_page(
        &self,
        parent: &PageId,
        title: &str,
        blocks: Vec<NewBlock>,
    ) -> BoxFuture<'static, Result<bongos_notion_model::Page, ApiError>> {
        self.inner.create_page(parent, title, blocks)
    }

    fn search_pages(
        &self,
        query: &str,
    ) -> BoxFuture<'static, Result<Vec<bongos_notion_model::Page>, ApiError>> {
        self.inner.search_pages(query)
    }
}

struct Scene {
    workspace: Entity<Workspace>,
    messages: Rc<RefCell<Vec<String>>>,
    /// The leaf task's directory, which holds `notes/`.
    leaf: PathBuf,
    fake: FakeNotion,
    cx: VisualTestContext,
    _temp: TempDir,
}

/// A project `invoicing` with a Notion docs home and the focused leaf task `backfill` (`l1`),
/// holding `files` (paths relative to the leaf, written before the Work store loads), in a window
/// with `fake` behind the client factory and a token in the fake environment. The sync is on when
/// `enabled`.
async fn scene(
    cx: &mut TestAppContext,
    enabled: bool,
    fake: FakeNotion,
    files: &[(&str, String)],
) -> Scene {
    cx.executor().allow_parking();
    let temp = TempDir::new().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap().join("work");
    let project_dir = layout::project_dir(&root, "invoicing");
    write(
        &layout::project_file(&project_dir),
        "schema = 1\ntitle = \"Invoicing\"\n[docs_home]\nkind = \"notion\"\npage = \"\"\n",
    );
    write(
        &layout::task_file(&project_dir),
        &task_toml("g1", "Invoicing"),
    );
    let leaf = layout::child_dir(&project_dir, "backfill");
    write(&layout::task_file(&leaf), &task_toml("l1", "Backfill"));
    for (name, text) in files {
        write(&leaf.join(name), text);
    }

    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_emacs::init(cx);
        bongos_minibuffer::init(cx);
        bongos_notes::init(cx);
        crate::init(cx);
        NotionSync::init(cx, Arc::new(fake.clone()));
        install_credentials_provider(Arc::new(FakeCredentials::default()), cx);
        install_env(
            |name| (name == crate::ENV_VAR).then(|| TOKEN.to_string()),
            cx,
        );
        let api = fake.clone();
        install_client_factory(
            Arc::new(move |_| Arc::new(api.clone()) as Arc<dyn NotionApi>),
            cx,
        );
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store
                .set_user_settings(
                    &format!(
                        r#"{{
                            "notes": {{ "enabled": true }},
                            "notion": {{ "enabled": {enabled} }},
                            "work": {{ "enabled": true }},
                            "project_repository": {{ "enabled": false }}
                        }}"#
                    ),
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
            [
                bongos_notes::commands::TITLE_HOST,
                bongos_notes::commands::URL_HOST,
                bongos_notes::commands::SCOPE_HOST,
                crate::PULL_HOST,
            ]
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
        bongos_notes::register(workspace);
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
    cx.run_until_parked();
    Scene {
        workspace,
        messages,
        leaf,
        fake,
        cx,
        _temp: temp,
    }
}

/// Runs the executor until `check` holds; the budget only guards against a hang on a loaded
/// runner, it is not a delay.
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
    fn notes(&self) -> PathBuf {
        self.leaf.join("notes")
    }

    fn messages(&self) -> Vec<String> {
        self.messages.borrow().clone()
    }

    fn last_message(&self) -> Option<String> {
        self.messages.borrow().last().cloned()
    }

    /// Waits for the echo of the pull or refusal that follows.
    async fn wait_message(&mut self, text: &str) {
        let messages = self.messages.clone();
        wait_until(&mut self.cx, text, move |_| {
            messages.borrow().iter().any(|message| message == text)
        })
        .await;
    }

    async fn wait_message_after(&mut self, seen: usize) -> String {
        let messages = self.messages.clone();
        wait_until(&mut self.cx, "a message", move |_| {
            messages.borrow().len() > seen
        })
        .await;
        self.messages.borrow()[seen].clone()
    }

    /// The names under `notes/` (not the trash), sorted, hidden files included.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.notes())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name != ".trash")
            .collect();
        names.sort();
        names
    }

    fn trashed(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.notes().join(".trash"))
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    /// Pulls `path` with a bridge that stamps the pinned time.
    fn pull(&mut self, path: &Path) {
        let bridge = NotionBridgeImpl::with_clock(Arc::new(|| PULLED_AT.to_string()));
        let (leaf, path) = (self.leaf.clone(), path.to_path_buf());
        self.cx
            .update(|window, cx| bridge.pull(&leaf, &path, window, cx));
    }

    /// Pulls `path` and returns the one line it says.
    async fn pull_and_say(&mut self, path: &Path) -> String {
        let seen = self.messages.borrow().len();
        self.pull(path);
        self.wait_message_after(seen).await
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

    fn use_api(&mut self, api: Arc<dyn NotionApi>) {
        self.cx.update(|_, cx| {
            install_client_factory(Arc::new(move |_| api.clone()), cx);
        });
    }
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn sidecar(note: &Path) -> Snapshot {
    Snapshot::read(&sidecar_path(note)).unwrap()
}

#[gpui::test]
async fn a_link_pull_writes_the_note_its_sidecar_and_the_artifact_entry_and_trashes_the_link(
    cx: &mut TestAppContext,
) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Hello", "World"]);
    let url = page.url();
    let mut scene = scene(
        cx,
        true,
        fake,
        &[
            (
                "notes/spec.link.toml",
                link_text(&url, "Spec", "page", false),
            ),
            (
                "artifacts.toml",
                shared_entry("notes/spec.link.toml", "The spec page"),
            ),
        ],
    )
    .await;
    let link = scene.notes().join("spec.link.toml");

    let said = scene.pull_and_say(&link).await;
    assert_eq!(said, "Pulled \"Spec\" into spec.md");

    let note = scene.notes().join("spec.md");
    assert_eq!(read(&note), "# Spec\n\nHello\n\nWorld\n");
    let snapshot = sidecar(&note);
    assert_eq!(snapshot.url, url);
    assert_eq!(snapshot.page_id, page.as_str());
    assert_eq!(snapshot.title, "Spec");
    assert_eq!(snapshot.pulled_at, PULLED_AT);
    assert_eq!(snapshot.local_hash, local_hash(read(&note)));
    assert!(!has_local_edits(read(&note), &snapshot));
    assert_eq!(snapshot.blocks.len(), 2);
    assert!(
        snapshot
            .blocks
            .iter()
            .all(|block| block.hash.starts_with("sha256:"))
    );
    assert!(!pending_path(&sidecar_path(&note)).exists());

    // The link record is in the trash, and nothing else is in the notes folder.
    assert_eq!(scene.trashed(), ["spec.link.toml"]);
    assert_eq!(scene.names(), [".spec.md.notion.toml", "spec.md"]);

    // The note is an artifact with the link's visibility and description.
    let artifacts = read_task_artifacts(&scene.leaf).unwrap();
    let entry = artifacts
        .artifacts
        .iter()
        .find(|artifact| artifact.path == "notes/spec.md")
        .expect("an entry for the note");
    assert_eq!(entry.visibility, Some(Visibility::Shared));
    assert_eq!(entry.description, "The spec page");

    // The file opens in the active pane.
    scene.wait_open(&note).await;
}

#[gpui::test]
async fn a_pull_takes_a_free_name_and_a_pending_title_takes_the_page_title(
    cx: &mut TestAppContext,
) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Hello"]);
    let other = seed(&fake, "Roadmap", &["Later"]);
    let mut scene = scene(
        cx,
        true,
        fake,
        &[
            ("notes/spec.md", "# My own spec\n".to_string()),
            (
                "notes/spec.link.toml",
                link_text(&page.url(), "Spec", "page", false),
            ),
            (
                "notes/untitled.link.toml",
                link_text(&other.url(), &other.url(), "page", true),
            ),
        ],
    )
    .await;
    let (spec_link, untitled_link) = (
        scene.notes().join("spec.link.toml"),
        scene.notes().join("untitled.link.toml"),
    );

    scene.pull_and_say(&spec_link).await;
    assert_eq!(read(&scene.notes().join("spec.md")), "# My own spec\n");
    assert_eq!(read(&scene.notes().join("spec-2.md")), "# Spec\n\nHello\n");

    scene.pull_and_say(&untitled_link).await;
    assert_eq!(
        read(&scene.notes().join("roadmap.md")),
        "# Roadmap\n\nLater\n"
    );
    assert!(!scene.names().contains(&"untitled.md".to_string()));
}

#[gpui::test]
async fn an_unshared_page_names_it_and_writes_nothing(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Hello"]);
    fake.unshare(&page);
    let mut scene = scene(
        cx,
        true,
        fake,
        &[(
            "notes/spec.link.toml",
            link_text(&page.url(), "Spec", "page", false),
        )],
    )
    .await;
    let link = scene.notes().join("spec.link.toml");

    let said = scene.pull_and_say(&link).await;
    assert_eq!(
        said,
        "Notion page \"Spec\" is not shared with your bongos integration. In Notion, open the \
         page, choose \u{2022}\u{2022}\u{2022} > Connections, and add the integration (or add it \
         on a parent page)."
    );
    assert_eq!(scene.names(), ["spec.link.toml"]);
    assert!(scene.trashed().is_empty());
    assert!(!scene.leaf.join("artifacts.toml").exists());
}

#[gpui::test]
async fn a_failure_on_the_second_children_page_writes_nothing(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let texts: Vec<String> = (0..150).map(|n| format!("paragraph {n}")).collect();
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    let page = seed(&fake, "Long", &texts);
    let mut scene = scene(
        cx,
        true,
        fake.clone(),
        &[(
            "notes/long.link.toml",
            link_text(&page.url(), "Long", "page", false),
        )],
    )
    .await;
    scene.use_api(Arc::new(Wrapped::fails_second_page(fake)));
    let link = scene.notes().join("long.link.toml");

    let said = scene.pull_and_say(&link).await;
    assert_eq!(said, "Could not reach Notion: connection reset");
    assert_eq!(scene.names(), ["long.link.toml"]);
    assert!(scene.trashed().is_empty());
    assert!(!scene.leaf.join("artifacts.toml").exists());
}

#[gpui::test]
async fn a_failed_request_says_why_and_never_quotes_the_token(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Hello"]);
    let mut scene = scene(
        cx,
        true,
        fake,
        &[(
            "notes/spec.link.toml",
            link_text(&page.url(), "Spec", "page", false),
        )],
    )
    .await;
    let link = scene.notes().join("spec.link.toml");

    scene.fake.fail_next(ApiError::Unauthorized);
    assert_eq!(
        scene.pull_and_say(&link).await,
        "Notion rejected the token; run notion: set token."
    );

    scene
        .fake
        .fail_next(ApiError::Server(format!("bad gateway for {TOKEN}")));
    let said = scene.pull_and_say(&link).await;
    assert_eq!(said, "Could not reach Notion: bad gateway for [redacted]");
    assert!(!said.contains(TOKEN));
    assert_eq!(scene.names(), ["spec.link.toml"]);
}

#[gpui::test]
async fn a_page_over_the_block_cap_is_refused_and_writes_nothing(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = fake.add_page("Huge");
    let blocks = (0..=bongos_notion_model::MAX_TREE_BLOCKS)
        .map(|_| NewBlock::new(BlockKind::Divider))
        .collect();
    fake.add_blocks(&BlockId::from(&page), blocks);
    let mut scene = scene(
        cx,
        true,
        fake,
        &[(
            "notes/huge.link.toml",
            link_text(&page.url(), "Huge", "page", false),
        )],
    )
    .await;
    let link = scene.notes().join("huge.link.toml");

    let said = scene.pull_and_say(&link).await;
    assert_eq!(
        said,
        "Notion page \"Huge\" has more than 10000 blocks; it is too large to pull."
    );
    assert_eq!(scene.names(), ["huge.link.toml"]);
}

#[gpui::test]
async fn a_database_link_is_refused_without_a_request(cx: &mut TestAppContext) {
    let database = "https://www.notion.so/acme/0123456789abcdef0123456789abcdef?v=fedcba9876543210fedcba9876543210";
    let mut scene = scene(
        cx,
        true,
        FakeNotion::new(),
        &[(
            "notes/tasks.link.toml",
            link_text(database, "Tasks", "database", false),
        )],
    )
    .await;
    let link = scene.notes().join("tasks.link.toml");

    let said = scene.pull_and_say(&link).await;
    assert_eq!(
        said,
        "Notion databases are not synced; open it in the browser."
    );
    assert_eq!(said, DATABASE_MESSAGE);
    assert!(scene.fake.calls().is_empty());
    assert_eq!(scene.names(), ["tasks.link.toml"]);
}

#[gpui::test]
async fn a_dirty_buffer_refuses_a_pull_before_any_request(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Hello"]);
    let mut scene = scene(
        cx,
        true,
        fake,
        &[(
            "notes/spec.link.toml",
            link_text(&page.url(), "Spec", "page", false),
        )],
    )
    .await;
    let link = scene.notes().join("spec.link.toml");
    scene.pull_and_say(&link).await;
    let note = scene.notes().join("spec.md");
    scene.wait_open(&note).await;

    let editor = scene.workspace.read_with(&scene.cx, |workspace, cx| {
        workspace
            .active_item(cx)
            .and_then(|item| item.downcast::<Editor>())
            .expect("the note is open")
    });
    editor.update_in(&mut scene.cx, |editor, window, cx| {
        editor.insert("unsaved ", window, cx)
    });
    let calls = scene.fake.calls().len();
    let before = read(&note);

    assert_eq!(scene.pull_and_say(&note).await, "Save spec.md first.");
    assert_eq!(scene.fake.calls().len(), calls, "nothing was requested");
    assert_eq!(read(&note), before);
}

#[gpui::test]
async fn a_link_and_a_pulled_note_of_the_same_page_repull_into_the_note(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Hello"]);
    let record = link_text(&page.url(), "Spec", "page", false);
    let mut scene = scene(cx, true, fake, &[("notes/spec.link.toml", record.clone())]).await;
    let link = scene.notes().join("spec.link.toml");
    scene.pull_and_say(&link).await;
    let note = scene.notes().join("spec.md");
    assert_eq!(scene.trashed(), ["spec.link.toml"]);

    // A crash after the sidecar was promoted and before the link was trashed leaves both; the
    // page has grown meanwhile.
    write(&link, &record);
    scene
        .fake
        .add_blocks(&BlockId::from(&page), vec![paragraph("More")]);
    scene.pull_and_say(&link).await;

    assert_eq!(read(&note), "# Spec\n\nHello\n\nMore\n");
    assert_eq!(sidecar(&note).blocks.len(), 2);
    assert_eq!(scene.names(), [".spec.md.notion.toml", "spec.md"]);
    assert_eq!(scene.trashed(), ["spec-2.link.toml", "spec.link.toml"]);
}

#[gpui::test]
async fn a_repull_with_local_edits_refuses_and_keeps_everything(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Hello"]);
    let record = link_text(&page.url(), "Spec", "page", false);
    let mut scene = scene(cx, true, fake, &[("notes/spec.link.toml", record.clone())]).await;
    let link = scene.notes().join("spec.link.toml");
    scene.pull_and_say(&link).await;
    let note = scene.notes().join("spec.md");
    fs::write(&note, "# Spec\n\nHello, edited here\n").unwrap();
    // The link of a crashed first pull is still there too.
    write(&link, &record);
    let calls = scene.fake.calls().len();

    for target in [note.clone(), link.clone()] {
        assert_eq!(
            scene.pull_and_say(&target).await,
            "\"Spec\" has local edits; merging is not available yet."
        );
    }
    assert_eq!(scene.fake.calls().len(), calls, "nothing was requested");
    assert_eq!(read(&note), "# Spec\n\nHello, edited here\n");
    assert_eq!(read(&link), record, "the link record is kept");
    assert_eq!(scene.trashed(), ["spec.link.toml"]);
}

#[gpui::test]
async fn a_document_being_synced_refuses_a_second_pull(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Hello"]);
    let mut scene = scene(
        cx,
        true,
        fake,
        &[(
            "notes/spec.link.toml",
            link_text(&page.url(), "Spec", "page", false),
        )],
    )
    .await;
    let link = scene.notes().join("spec.link.toml");
    let claim = scene.cx.update(|_, cx| {
        NotionSync::global(cx)
            .read(cx)
            .claim_document(&link, "Spec")
            .unwrap()
    });

    assert_eq!(
        scene.pull_and_say(&link).await,
        "Spec is already being synced."
    );
    assert!(scene.fake.calls().is_empty());
    drop(claim);
    scene.pull_and_say(&link).await;
    assert!(scene.notes().join("spec.md").exists());
}

#[gpui::test]
async fn fetch_title_fills_the_add_link_prompt(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Quarterly plan", &["Hello"]);
    let mut scene = scene(cx, true, fake, &[]).await;
    scene.cx.update(|_, cx| {
        let bridge = notion_bridge(cx).expect("the bridge is installed once the sync is on");
        assert!(
            bridge.has_token(cx),
            "the token was read when the bridge was installed"
        );
    });

    scene.cx.dispatch_action(notes::AddLink);
    scene.wait_prompt().await;
    scene.cx.simulate_input(&page.url());
    scene.cx.run_until_parked();
    scene.cx.dispatch_action(minibuffer::Confirm);
    scene.cx.run_until_parked();
    // The title prompt is open; the fetched title lands in it while nothing was typed.
    let workspace = scene.workspace.clone();
    wait_until(&mut scene.cx, "the fetched title", move |cx| {
        workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_modal::<SessionView>(cx)
                .is_some_and(|view| {
                    view.read(cx).prompt_text() == "Link title: " && view.read(cx).status() == ""
                })
        })
    })
    .await;
    scene.cx.dispatch_action(minibuffer::Confirm);
    scene.wait_message("Added quarterly-plan.link.toml").await;
    let link = NoteLink::parse(&read(&scene.notes().join("quarterly-plan.link.toml"))).unwrap();
    assert_eq!(link.title, "Quarterly plan");
    assert!(!link.title_pending());
}

impl Scene {
    async fn wait_prompt(&mut self) {
        let workspace = self.workspace.clone();
        wait_until(&mut self.cx, "a prompt", move |cx| {
            workspace.read_with(cx, |workspace, cx| {
                workspace.active_modal::<SessionView>(cx).is_some()
            })
        })
        .await;
    }
}

#[gpui::test]
async fn with_the_setting_off_the_bridge_has_no_token_and_pull_echoes_the_off_message(
    cx: &mut TestAppContext,
) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Hello"]);
    let mut scene = scene(
        cx,
        false,
        fake,
        &[(
            "notes/spec.link.toml",
            link_text(&page.url(), "Spec", "page", false),
        )],
    )
    .await;
    scene.cx.update(|_, cx| {
        assert!(
            notion_bridge(cx).is_none(),
            "nothing is installed until the sync is first on"
        );
    });
    let link = scene.notes().join("spec.link.toml");

    // Turn it on, then off again: the bridge stays, and answers as if it were not there.
    for enabled in [true, false] {
        scene.cx.update(|_, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.notion.get_or_insert_default().enabled = Some(enabled);
                });
            });
        });
        scene.cx.run_until_parked();
    }
    scene.cx.update(|window, cx| {
        let bridge = notion_bridge(cx).expect("installed and never removed");
        assert!(!bridge.has_token(cx));
        let scope = bongos_notes::Scope {
            kind: bongos_notes::ScopeKind::Task,
            directory: scene.leaf.join("notes"),
            id: "l1".to_string(),
            title: "Backfill".to_string(),
            writable: true,
            archived: false,
        };
        assert!(
            docs_home_is_git(&scope, cx),
            "the probe answers git, so the list offers no Notion entry"
        );
        let title = bridge.fetch_title(&page.url(), cx);
        let error = futures::executor::block_on(title).unwrap_err();
        assert_eq!(error.to_string(), OFF_MESSAGE);
        bridge.pull(&scene.leaf, &link, window, cx);
    });
    scene.cx.run_until_parked();
    assert_eq!(scene.messages(), [OFF_MESSAGE]);
    assert!(scene.fake.calls().is_empty(), "nothing was sent");
    assert_eq!(scene.names(), ["spec.link.toml"]);
}

#[gpui::test]
async fn notion_pull_asks_which_page_and_pulls_it(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Hello"]);
    let mut scene = scene(
        cx,
        true,
        fake,
        &[
            (
                "notes/spec.link.toml",
                link_text(&page.url(), "Spec", "page", false),
            ),
            ("notes/plain.md", "# Plain\n".to_string()),
        ],
    )
    .await;

    dispatch("notion::Pull", &mut scene.cx);
    scene.wait_prompt().await;
    let prompt = scene.workspace.read_with(&scene.cx, |workspace, cx| {
        workspace
            .active_modal::<SessionView>(cx)
            .map(|view| view.read(cx).prompt_text().to_string())
    });
    assert_eq!(prompt.as_deref(), Some("Pull from Notion: "));
    scene.cx.simulate_input("Spec");
    scene.cx.run_until_parked();
    scene.cx.dispatch_action(minibuffer::Confirm);
    scene.wait_message("Pulled \"Spec\" into spec.md").await;
    assert_eq!(read(&scene.notes().join("spec.md")), "# Spec\n\nHello\n");
    assert_eq!(
        scene.last_message().as_deref(),
        Some("Pulled \"Spec\" into spec.md")
    );
}

impl Scene {
    /// Pulls `link` into `spec.md`, grows the page, and holds the next fetch at a gate.
    async fn pull_then_hold_the_next_fetch(&mut self, link: &Path) -> oneshot::Sender<()> {
        assert_eq!(
            self.pull_and_say(link).await,
            "Pulled \"Spec\" into spec.md"
        );
        let page = sidecar(&self.notes().join("spec.md")).page_id;
        self.fake.add_blocks(
            &BlockId::from(&bongos_notion_model::parse_page(&page).unwrap()),
            vec![paragraph("More")],
        );
        let (gate, opener) = Gate::new();
        self.use_api(Arc::new(Wrapped::gated(self.fake.clone(), gate.clone())));
        let seen = self.messages.borrow().len();
        self.pull(&self.notes().join("spec.md"));
        wait_until(&mut self.cx, "the fetch to start", move |_| gate.waiting()).await;
        assert_eq!(
            self.messages.borrow().len(),
            seen,
            "the pull is still running"
        );
        opener
    }

    fn active_editor(&self) -> Entity<Editor> {
        self.workspace.read_with(&self.cx, |workspace, cx| {
            workspace
                .active_item(cx)
                .and_then(|item| item.downcast::<Editor>())
                .expect("an editor is open")
        })
    }
}

#[gpui::test]
async fn a_note_saved_with_edits_during_the_fetch_is_kept_and_the_pull_refused(
    cx: &mut TestAppContext,
) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Hello"]);
    let mut scene = scene(
        cx,
        true,
        fake,
        &[(
            "notes/spec.link.toml",
            link_text(&page.url(), "Spec", "page", false),
        )],
    )
    .await;
    let link = scene.notes().join("spec.link.toml");
    let note = scene.notes().join("spec.md");
    let opener = scene.pull_then_hold_the_next_fetch(&link).await;
    let before = fs::read(sidecar_path(&note)).unwrap();

    // The note is saved with edits while the page is being fetched.
    fs::write(&note, "# Spec\n\nHello, saved meanwhile\n").unwrap();
    let seen = scene.messages.borrow().len();
    opener.send(()).unwrap();

    assert_eq!(
        scene.wait_message_after(seen).await,
        "\"Spec\" has local edits; merging is not available yet."
    );
    assert_eq!(read(&note), "# Spec\n\nHello, saved meanwhile\n");
    assert_eq!(fs::read(sidecar_path(&note)).unwrap(), before);
    assert!(!pending_path(&sidecar_path(&note)).exists());
}

#[gpui::test]
async fn a_note_edited_unsaved_during_the_fetch_refuses_the_pull(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Hello"]);
    let mut scene = scene(
        cx,
        true,
        fake,
        &[(
            "notes/spec.link.toml",
            link_text(&page.url(), "Spec", "page", false),
        )],
    )
    .await;
    let link = scene.notes().join("spec.link.toml");
    let note = scene.notes().join("spec.md");
    let opener = scene.pull_then_hold_the_next_fetch(&link).await;
    scene.wait_open(&note).await;
    let before = (read(&note), fs::read(sidecar_path(&note)).unwrap());

    let editor = scene.active_editor();
    editor.update_in(&mut scene.cx, |editor, window, cx| {
        editor.insert("unsaved ", window, cx)
    });
    let seen = scene.messages.borrow().len();
    opener.send(()).unwrap();

    assert_eq!(scene.wait_message_after(seen).await, "Save spec.md first.");
    assert_eq!(
        (read(&note), fs::read(sidecar_path(&note)).unwrap()),
        before
    );
}

#[gpui::test]
async fn a_link_record_with_unsaved_edits_refuses_a_first_pull(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Hello"]);
    let record = link_text(&page.url(), "Spec", "page", false);
    let mut scene = scene(cx, true, fake, &[("notes/spec.link.toml", record.clone())]).await;
    let link = scene.notes().join("spec.link.toml");
    let workspace = scene.workspace.clone();
    workspace.update_in(&mut scene.cx, |workspace, window, cx| {
        workspace
            .open_abs_path(link.clone(), workspace::OpenOptions::default(), window, cx)
            .detach();
    });
    scene.wait_open(&link).await;
    let editor = scene.active_editor();
    editor.update_in(&mut scene.cx, |editor, window, cx| {
        editor.insert("# unsaved\n", window, cx)
    });

    assert_eq!(
        scene.pull_and_say(&link).await,
        "Save spec.link.toml first."
    );
    assert!(scene.fake.calls().is_empty(), "nothing was requested");
    assert_eq!(read(&link), record);
    assert_eq!(scene.names(), ["spec.link.toml"]);
    assert!(scene.trashed().is_empty());
}

#[gpui::test]
async fn two_pulls_of_one_scope_at_once_both_land(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let spec = seed(&fake, "Spec", &["Hello"]);
    let roadmap = seed(&fake, "Roadmap", &["Later"]);
    let mut scene = scene(
        cx,
        true,
        fake,
        &[
            (
                "notes/spec.link.toml",
                link_text(&spec.url(), "Spec", "page", false),
            ),
            (
                "notes/roadmap.link.toml",
                link_text(&roadmap.url(), "Roadmap", "page", false),
            ),
        ],
    )
    .await;

    scene.pull(&scene.notes().join("spec.link.toml"));
    scene.pull(&scene.notes().join("roadmap.link.toml"));
    scene.wait_message("Pulled \"Spec\" into spec.md").await;
    scene
        .wait_message("Pulled \"Roadmap\" into roadmap.md")
        .await;

    assert_eq!(
        scene.names(),
        [
            ".roadmap.md.notion.toml",
            ".spec.md.notion.toml",
            "roadmap.md",
            "spec.md"
        ]
    );
    assert_eq!(scene.trashed(), ["roadmap.link.toml", "spec.link.toml"]);
}

fn new_pulled_note(dir: &Path, name: &str, page: &str) -> PathBuf {
    let note = dir.join(name);
    let mut snapshot = Snapshot::new(format!("https://www.notion.so/{page}"), page);
    snapshot.title = "Spec".to_string();
    pull::write_pulled(&note, "# Spec\n", &mut snapshot, Mode::Create).unwrap();
    note
}

const PAGE: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn write_pulled_leaves_the_note_and_its_sidecar_and_no_pending_file() {
    let temp = TempDir::new().unwrap();
    let note = new_pulled_note(temp.path(), "spec.md", PAGE);
    assert_eq!(read(&note), "# Spec\n");
    let snapshot = sidecar(&note);
    assert_eq!(snapshot.local_hash, local_hash("# Spec\n"));
    assert!(!pending_path(&sidecar_path(&note)).exists());
    assert!(!SnapshotPaths::for_note(&note).creating.exists());
}

#[test]
fn a_first_write_never_replaces_an_existing_file() {
    let temp = TempDir::new().unwrap();
    let note = temp.path().join("spec.md");
    fs::write(&note, "mine").unwrap();
    let mut snapshot = Snapshot::new("https://www.notion.so/x", PAGE);
    let error = pull::write_pulled(&note, "# Spec\n", &mut snapshot, Mode::Create).unwrap_err();
    assert!(error.to_string().contains("spec.md"), "{error}");
    assert_eq!(read(&note), "mine");
    let mut names: Vec<_> = fs::read_dir(temp.path())
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    names.sort();
    assert_eq!(names, ["spec.md"], "no sidecar and no pending file");
}

#[test]
fn a_markdown_write_that_fails_leaves_no_pending_file_and_the_old_sidecar() {
    let temp = TempDir::new().unwrap();
    let note = new_pulled_note(temp.path(), "spec.md", PAGE);
    let before = fs::read(sidecar_path(&note)).unwrap();
    // Replacing a directory by a file fails, after the pending snapshot was written.
    let blocked = temp.path().join("blocked.md");
    fs::create_dir(&blocked).unwrap();
    fs::write(blocked.join("inside"), "x").unwrap();
    let mut snapshot = Snapshot::new("https://www.notion.so/x", PAGE);
    assert!(pull::write_pulled(&blocked, "# New\n", &mut snapshot, Mode::Replace).is_err());
    assert!(!pending_path(&sidecar_path(&blocked)).exists());
    assert!(!sidecar_path(&blocked).exists());
    assert_eq!(fs::read(sidecar_path(&note)).unwrap(), before);
}

#[test]
fn a_crash_after_the_markdown_is_finished_by_the_next_pull_of_the_link() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let notes = dir.join("notes");
    let link = notes.join("spec.link.toml");
    let url = format!("https://www.notion.so/{PAGE}");
    write(&link, &link_text(&url, "Spec", "page", false));
    // The pull got as far as the markdown: the pending snapshot is there, the sidecar is not.
    let note = notes.join("spec.md");
    let mut snapshot = Snapshot::new(&url, PAGE);
    snapshot.local_hash = local_hash("# Spec\n");
    bongos_notion_model::write_pending(&sidecar_path(&note), &snapshot).unwrap();
    fs::write(&note, "# Spec\n").unwrap();

    let Plan::Repull(repull) = pull::plan(dir, &link).unwrap() else {
        panic!("the link is a stale one: its note exists");
    };
    assert_eq!(repull.note, note);
    assert!(!repull.local_edits);
    assert_eq!(
        repull.stale_link.as_ref().map(|(path, _)| path),
        Some(&link)
    );
    assert!(
        sidecar_path(&note).exists(),
        "recovery promoted the snapshot"
    );
    assert!(!pending_path(&sidecar_path(&note)).exists());
}

#[gpui::test]
async fn a_crash_before_the_markdown_leaves_a_first_pull_to_run_again(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Hello"]);
    let url = page.url();
    // The pull that crashed had written the note's manifest entry, a copy of the link's, and its
    // pending snapshot, but never the markdown.
    let manifest = format!(
        "{}[[artifact]]\npath = \"notes/spec.md\"\ndescription = \"The spec page\"\n\
         visibility = \"shared\"\n",
        shared_entry("notes/spec.link.toml", "The spec page")
    );
    let mut scene = scene(
        cx,
        true,
        fake,
        &[
            (
                "notes/spec.link.toml",
                link_text(&url, "Spec", "page", false),
            ),
            ("artifacts.toml", manifest),
        ],
    )
    .await;
    let (link, note) = (
        scene.notes().join("spec.link.toml"),
        scene.notes().join("spec.md"),
    );
    let mut snapshot = Snapshot::new(&url, page.as_str());
    snapshot.local_hash = local_hash("# Spec\n");
    bongos_notion_model::write_pending(&sidecar_path(&note), &snapshot).unwrap();

    assert_eq!(
        scene.pull_and_say(&link).await,
        "Pulled \"Spec\" into spec.md"
    );
    assert_eq!(read(&note), "# Spec\n\nHello\n");
    assert!(!pending_path(&sidecar_path(&note)).exists());
    assert_eq!(scene.names(), [".spec.md.notion.toml", "spec.md"]);
    assert_eq!(scene.trashed(), ["spec.link.toml"]);
    let artifacts = read_task_artifacts(&scene.leaf).unwrap();
    let entries: Vec<_> = artifacts
        .artifacts
        .iter()
        .filter(|artifact| artifact.path.starts_with("notes/spec"))
        .filter(|artifact| artifact.path.ends_with(".md"))
        .collect();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].path, "notes/spec.md");
    assert_eq!(entries[0].visibility, Some(Visibility::Shared));
    assert_eq!(entries[0].description, "The spec page");
}

#[test]
fn a_note_plan_reports_local_edits_and_a_missing_sidecar() {
    let temp = TempDir::new().unwrap();
    let note = new_pulled_note(temp.path(), "spec.md", PAGE);
    let Plan::Repull(clean) = pull::plan(temp.path(), &note).unwrap() else {
        panic!("a pulled note");
    };
    assert!(!clean.local_edits);
    fs::write(&note, "# Spec\n\nedited\n").unwrap();
    let Plan::Repull(edited) = pull::plan(temp.path(), &note).unwrap() else {
        panic!("a pulled note");
    };
    assert!(edited.local_edits);

    let plain = temp.path().join("plain.md");
    fs::write(&plain, "# Plain\n").unwrap();
    assert_eq!(
        pull::plan(temp.path(), &plain).unwrap_err(),
        "plain.md was not pulled from Notion."
    );
}

#[test]
fn the_errors_of_a_request_read_as_the_design_words_them() {
    let token = Token::new(TOKEN).unwrap();
    assert_eq!(
        api_message(&ApiError::NotShared, "https://www.notion.so/x", &token),
        "Notion page \"https://www.notion.so/x\" is not shared with your bongos integration. In \
         Notion, open the page, choose \u{2022}\u{2022}\u{2022} > Connections, and add the \
         integration (or add it on a parent page)."
    );
    assert_eq!(
        api_message(&ApiError::Unauthorized, "Spec", &token),
        "Notion rejected the token; run notion: set token."
    );
    for error in [
        ApiError::Network("timed out".into()),
        ApiError::Server("timed out".into()),
    ] {
        assert_eq!(
            api_message(&error, "Spec", &token),
            "Could not reach Notion: timed out"
        );
    }
    for error in [
        ApiError::Validation(format!("echo {TOKEN}")),
        ApiError::NotFound,
        ApiError::Conflict,
        ApiError::RateLimited { retry_after: None },
        ApiError::TooLarge,
    ] {
        let said = api_message(&error, TOKEN, &token);
        assert!(!said.contains(TOKEN), "{said}");
    }
}

#[test]
fn a_rendered_page_is_what_a_pull_writes() {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Hello"]);
    let tree = futures::executor::block_on(bongos_notion_model::fetch_tree(&fake, &page)).unwrap();
    let rendered = render::page(&tree.page, &tree.blocks);
    let snapshot = pull::build_snapshot(&tree, &rendered, "https://x", PULLED_AT, None);
    assert_eq!(snapshot.pulled_at, PULLED_AT);
    assert_eq!(snapshot.blocks[0].markdown, "Hello");
    assert!(snapshot.blocks[0].hash.starts_with("sha256:"));
}
