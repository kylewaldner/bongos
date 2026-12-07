//! Tests of `notion: new page`: the refusals that send nothing, the requests a creation sends (read
//! from the fake's call log), what a failure leaves behind and what the retry then offers, and the
//! parent picker. They run against the fake Notion and a Work store over a temporary tree; nothing
//! reaches the network or a real token, and no time is read: the clock hands out numbered ticks.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ::fs::RealFs;
use bongos_minibuffer::SessionView;
use bongos_notes::NotionBridge;
use bongos_notion_model::fake::{Call, FakeNotion};
use bongos_notion_model::snapshot::{creating_path, sidecar_path};
use bongos_notion_model::{
    ApiError, Block, BlockId, BlockKind, ChildrenPage, NewBlock, NotionApi, Page, PageId, Snapshot,
    has_local_edits, local_hash, placeholder_link,
};
use bongos_work::{Focus, WorkDirs, WorkStore};
use bongos_work_model::layout;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::{BorrowAppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use project::Project;
use serde_json::json;
use settings::SettingsStore;
use tempfile::TempDir;
use workspace::{AppState, MinibufferRouting, MultiWorkspace, Workspace};
use zed_actions::minibuffer;

use crate::bridge::{Clock, NotionBridgeImpl};
use crate::new_page::{
    self, Marker, NOTHING_CREATED_MESSAGE, PARENT_PROMPT, already_a_page_message, link_question,
};
use crate::push::{DECLINED_MESSAGE, NOTHING_TO_PUSH_MESSAGE};
use crate::sync::NotionSync;
use crate::token_tests::FakeCredentials;
use crate::{GIT_HOME_MESSAGE, install_client_factory, install_credentials_provider, install_env};

const TOKEN: &str = "secret_new_page_test_token";

/// The calls that change Notion.
const WRITES: [&str; 5] = ["update", "append", "delete", "set_title", "create_page"];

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

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// An `artifacts.toml` that gives `key` the visibility `visibility`.
fn entry(key: &str, visibility: &str) -> String {
    format!(
        "schema = 1\n[[artifact]]\npath = \"{key}\"\ndescription = \"A note\"\n\
         visibility = \"{visibility}\"\n"
    )
}

/// A note of `count` paragraphs under the title `Spec`.
fn long_note(count: usize) -> String {
    let lines: Vec<String> = (0..count).map(|index| format!("Line {index:03}")).collect();
    format!("# Spec\n\n{}\n", lines.join("\n\n"))
}

/// What the scripted Notion does besides answering like the fake.
#[derive(Default)]
struct Script {
    /// The next `create_page` is refused with this error and never reaches the fake.
    reject_create: Option<ApiError>,
    /// The next `create_page` reaches the fake, but the answer is lost: it fails with this error.
    lose_create: Option<ApiError>,
    /// The `append` with this number (from 1) is refused and never reaches the fake.
    fail_append: Option<usize>,
    appends: usize,
    /// The requests that carry blocks, with how many blocks each carried.
    sizes: Vec<(&'static str, usize)>,
    /// The pages the creations made, with their parents.
    created: Vec<(PageId, Page)>,
}

/// A Notion that answers like the fake, lists the pages created under a page among its children as
/// `child_page` blocks, as Notion does, and fails on demand.
#[derive(Clone)]
struct Scripted {
    inner: FakeNotion,
    script: Arc<Mutex<Script>>,
}

impl Scripted {
    fn new(inner: FakeNotion) -> Self {
        Self {
            inner,
            script: Arc::default(),
        }
    }

    fn script(&self) -> std::sync::MutexGuard<'_, Script> {
        self.script.lock().unwrap()
    }
}

fn failed<T: Send + 'static>(error: ApiError) -> BoxFuture<'static, Result<T, ApiError>> {
    futures::future::ready(Err(error)).boxed()
}

impl NotionApi for Scripted {
    fn me(&self) -> BoxFuture<'static, Result<String, ApiError>> {
        self.inner.me()
    }

    fn page(&self, id: &PageId) -> BoxFuture<'static, Result<Page, ApiError>> {
        self.inner.page(id)
    }

    fn children(
        &self,
        id: &BlockId,
        cursor: Option<String>,
    ) -> BoxFuture<'static, Result<ChildrenPage, ApiError>> {
        let first = cursor.is_none();
        let inner = self.inner.children(id, cursor);
        let pages: Vec<Page> = self
            .script()
            .created
            .iter()
            .filter(|(parent, _)| parent.as_str() == id.as_str() && first)
            .map(|(_, page)| page.clone())
            .collect();
        async move {
            let mut listing = inner.await?;
            for page in pages {
                let raw = json!({
                    "object": "block",
                    "id": page.id.as_str(),
                    "type": "child_page",
                    "child_page": { "title": page.title },
                    "has_children": false,
                    "last_edited_time": "",
                });
                listing.blocks.push(Block::from_json(&raw).unwrap());
            }
            Ok(listing)
        }
        .boxed()
    }

    fn append(
        &self,
        parent: &BlockId,
        after: Option<&BlockId>,
        blocks: Vec<NewBlock>,
    ) -> BoxFuture<'static, Result<Vec<Block>, ApiError>> {
        {
            let mut script = self.script();
            script.appends += 1;
            script.sizes.push(("append", blocks.len()));
            if script.fail_append == Some(script.appends) {
                return failed(ApiError::Server("boom".into()));
            }
        }
        self.inner.append(parent, after, blocks)
    }

    fn update(&self, id: &BlockId, block: NewBlock) -> BoxFuture<'static, Result<Block, ApiError>> {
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
    ) -> BoxFuture<'static, Result<Page, ApiError>> {
        let lost = {
            let mut script = self.script();
            script.sizes.push(("create_page", blocks.len()));
            if let Some(error) = script.reject_create.take() {
                return failed(error);
            }
            script.lose_create.take()
        };
        let created = self.inner.create_page(parent, title, blocks);
        let (script, parent) = (self.script.clone(), parent.clone());
        async move {
            let page = created.await?;
            script.lock().unwrap().created.push((parent, page.clone()));
            match lost {
                Some(error) => Err(error),
                None => Ok(page),
            }
        }
        .boxed()
    }

    fn search_pages(&self, query: &str) -> BoxFuture<'static, Result<Vec<Page>, ApiError>> {
        self.inner.search_pages(query)
    }
}

/// Where the project keeps its docs.
enum Home {
    Git,
    /// Notion, with this root page (its URL) when there is one.
    Notion(Option<String>),
}

struct Scene {
    workspace: Entity<Workspace>,
    messages: Rc<RefCell<Vec<String>>>,
    /// The leaf task's directory, which holds `notes/`.
    leaf: PathBuf,
    api: Scripted,
    ticks: Arc<AtomicUsize>,
    cx: VisualTestContext,
    _temp: TempDir,
}

/// A project `invoicing` with the docs home `home` and the focused leaf task `backfill` (`l1`),
/// holding `files` (paths relative to the leaf, written before the Work store loads), in a window
/// with the scripted `api` behind the client factory and a token in the fake environment. The sync
/// is on.
async fn scene(
    cx: &mut TestAppContext,
    api: Scripted,
    home: Home,
    files: &[(&str, String)],
) -> Scene {
    cx.executor().allow_parking();
    let temp = TempDir::new().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap().join("work");
    let project_dir = layout::project_dir(&root, "invoicing");
    let docs_home = match &home {
        Home::Git => "[docs_home]\nkind = \"git\"\npath = \"docs\"\n".to_string(),
        Home::Notion(page) => format!(
            "[docs_home]\nkind = \"notion\"\npage = \"{}\"\n",
            page.as_deref().unwrap_or_default()
        ),
    };
    write(
        &layout::project_file(&project_dir),
        &format!("schema = 1\ntitle = \"Invoicing\"\n{docs_home}"),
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
        NotionSync::init(cx, Arc::new(api.clone()));
        install_credentials_provider(Arc::new(FakeCredentials::default()), cx);
        install_env(
            |name| (name == crate::ENV_VAR).then(|| TOKEN.to_string()),
            cx,
        );
        let served = api.clone();
        install_client_factory(
            Arc::new(move |_| Arc::new(served.clone()) as Arc<dyn NotionApi>),
            cx,
        );
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store
                .set_user_settings(
                    r#"{
                        "notes": { "enabled": true },
                        "notion": { "enabled": true },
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
            [
                bongos_notes::commands::TITLE_HOST,
                bongos_notes::commands::URL_HOST,
                bongos_notes::commands::SCOPE_HOST,
                crate::PUSH_HOST,
                crate::CONFIRM_HOST,
                crate::NEW_PAGE_HOST,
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
        api,
        ticks: Arc::default(),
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

    fn fake(&self) -> &FakeNotion {
        &self.api.inner
    }

    /// The clock of a run: `tick 1`, `tick 2`, and so on, in the order the times are asked for.
    fn clock(&self) -> Clock {
        let ticks = self.ticks.clone();
        Arc::new(move || format!("tick {}", ticks.fetch_add(1, Ordering::SeqCst) + 1))
    }

    fn start(&mut self, note: &Path) {
        let clock = self.clock();
        let workspace = self.workspace.clone();
        let (leaf, note) = (self.leaf.clone(), note.to_path_buf());
        self.cx.update(|window, cx| {
            new_page::start(clock, workspace, leaf, note, window, cx);
        });
    }

    async fn wait_message_after(&mut self, seen: usize) -> String {
        let messages = self.messages.clone();
        wait_until(&mut self.cx, "a message", move |_| {
            messages.borrow().len() > seen
        })
        .await;
        self.messages.borrow()[seen].clone()
    }

    /// Runs `notion: new page` on `note` and returns the one line it says; it must not ask.
    async fn new_page_and_say(&mut self, note: &Path) -> String {
        let seen = self.messages.borrow().len();
        self.start(note);
        self.wait_message_after(seen).await
    }

    async fn wait_prompt(&mut self) -> String {
        for _ in 0..1200 {
            self.cx.run_until_parked();
            let asked = self.workspace.read_with(&self.cx, |workspace, cx| {
                let view = workspace.active_modal::<SessionView>(cx)?;
                Some(view.read(cx).prompt_text().to_string())
            });
            if let Some(asked) = asked {
                return asked;
            }
            self.cx.executor().timer(Duration::from_millis(25)).await;
        }
        panic!(
            "timed out waiting for a prompt; said so far: {:?}",
            self.messages.borrow()
        );
    }

    /// Answers the open question or picker with `answer`.
    fn answer(&mut self, answer: &str) {
        self.cx.simulate_input(answer);
        self.cx.run_until_parked();
        self.cx.dispatch_action(minibuffer::Confirm);
        self.cx.run_until_parked();
    }

    /// Runs `notion: new page`, picks the parent with `pick` and returns the line it says.
    async fn new_page_under(&mut self, note: &Path, pick: &str) -> String {
        let seen = self.messages.borrow().len();
        self.start(note);
        assert_eq!(self.wait_prompt().await, PARENT_PROMPT);
        self.answer(pick);
        self.wait_message_after(seen).await
    }

    fn push(&mut self, note: &Path) {
        let bridge = NotionBridgeImpl::new();
        let (leaf, note) = (self.leaf.clone(), note.to_path_buf());
        self.cx
            .update(|window, cx| bridge.push(&leaf, &note, window, cx));
    }

    async fn pull_and_say(&mut self, note: &Path) -> String {
        let seen = self.messages.borrow().len();
        let bridge = NotionBridgeImpl::new();
        let (leaf, note) = (self.leaf.clone(), note.to_path_buf());
        self.cx
            .update(|window, cx| bridge.pull(&leaf, &note, window, cx));
        self.wait_message_after(seen).await
    }

    async fn push_and_say(&mut self, note: &Path) -> String {
        let seen = self.messages.borrow().len();
        self.push(note);
        self.wait_message_after(seen).await
    }

    /// The ops of every call so far, in order.
    fn ops(&self) -> Vec<&'static str> {
        self.fake().calls().iter().map(|call| call.op).collect()
    }

    /// The calls since the `from`-th that changed Notion.
    fn writes_since(&self, from: usize) -> Vec<Call> {
        self.fake().calls()[from..]
            .iter()
            .filter(|call| WRITES.contains(&call.op))
            .cloned()
            .collect()
    }

    fn calls(&self) -> usize {
        self.fake().calls().len()
    }

    /// The `create_page` requests that carried blocks, however they ended.
    fn creations(&self) -> usize {
        self.api
            .script()
            .sizes
            .iter()
            .filter(|(op, _)| *op == "create_page")
            .count()
    }

    /// The page the last creation made.
    fn created(&self) -> Page {
        self.api.script().created.last().expect("a page").1.clone()
    }
}

fn sidecar(note: &Path) -> Snapshot {
    Snapshot::read(&sidecar_path(note)).unwrap()
}

fn marker_path(note: &Path) -> PathBuf {
    creating_path(&sidecar_path(note))
}

/// The blocks under a page as text, in order.
fn texts(fake: &FakeNotion, page: &PageId) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = None;
    loop {
        let listing =
            futures::executor::block_on(fake.children(&BlockId::from(page), cursor)).unwrap();
        out.extend(listing.blocks.iter().map(|block| {
            block
                .rich_text
                .iter()
                .map(|part| part.text.as_str())
                .collect::<String>()
        }));
        match listing.next_cursor {
            Some(next) => cursor = Some(next),
            None => return out,
        }
    }
}

/// A scene whose project keeps its docs in Notion under a root page, with `note` as the text note
/// `spec.md`, shared unless `shared` is false.
async fn publishing(cx: &mut TestAppContext, note: &str, shared: bool) -> (Scene, PageId, PathBuf) {
    let api = Scripted::new(FakeNotion::new());
    let root = api.inner.add_page("Docs root");
    let visibility = if shared { "shared" } else { "human-only" };
    let files = [
        ("notes/spec.md", note.to_string()),
        ("artifacts.toml", entry("notes/spec.md", visibility)),
    ];
    let scene = scene(cx, api, Home::Notion(Some(root.url())), &files).await;
    let path = scene.notes().join("spec.md");
    (scene, root, path)
}

#[gpui::test]
async fn a_note_becomes_a_page_under_the_root_and_a_push_sends_nothing(cx: &mut TestAppContext) {
    let note = "# Spec\n\nHello world\n\n- one\n- two\n";
    let (mut scene, root, path) = publishing(cx, note, true).await;
    let seen = scene.messages.borrow().len();

    scene.start(&path);
    assert_eq!(scene.wait_prompt().await, PARENT_PROMPT);
    assert_eq!(
        scene.ops(),
        ["search_pages"],
        "nothing but the search is sent before the pick"
    );
    scene.answer("");
    assert_eq!(
        scene.wait_message_after(seen).await,
        "Created Notion page \"Spec\"."
    );

    // Notion has the page under the root, with the note's blocks.
    let page = scene.created();
    assert_eq!(page.title, "Spec");
    assert_eq!(
        scene
            .fake()
            .calls()
            .iter()
            .filter(|call| call.op == "create_page")
            .collect::<Vec<_>>(),
        [&Call {
            op: "create_page",
            ids: vec![root.as_str().to_string()],
        }]
    );
    assert_eq!(texts(scene.fake(), &page.id), ["Hello world", "one", "two"]);

    // The note is linked: the sidecar names the page, the marker is gone, the markdown is as it was.
    let snapshot = sidecar(&path);
    assert_eq!(snapshot.page_id, page.id.as_str());
    assert_eq!(snapshot.url, page.url);
    assert_eq!(snapshot.title, "Spec");
    assert_eq!(snapshot.local_hash, local_hash(note));
    assert_eq!(snapshot.pulled_at, "tick 2", "the clock is the one given");
    assert!(!has_local_edits(read(&path), &snapshot));
    assert!(!marker_path(&path).exists(), "the marker is deleted");
    assert_eq!(read(&path), note);

    // A push with no edits finds nothing to send.
    let calls = scene.calls();
    assert_eq!(scene.push_and_say(&path).await, NOTHING_TO_PUSH_MESSAGE);
    assert!(scene.writes_since(calls).is_empty());
}

#[gpui::test]
async fn the_root_page_is_the_first_candidate_and_a_searched_page_is_picked_by_its_title(
    cx: &mut TestAppContext,
) {
    let (mut scene, root, path) = publishing(cx, "# Spec\n\nHello\n", true).await;
    let wiki = scene.fake().add_page("Team wiki");

    let said = scene.new_page_under(&path, "Team wiki").await;
    assert_eq!(said, "Created Notion page \"Spec\".");
    let parents: Vec<String> = scene
        .fake()
        .calls()
        .into_iter()
        .filter(|call| call.op == "create_page")
        .flat_map(|call| call.ids)
        .collect();
    assert_eq!(parents, [wiki.as_str().to_string()]);
    assert_ne!(root, wiki);
}

#[gpui::test]
async fn a_typed_url_picks_the_parent_when_the_project_has_no_root(cx: &mut TestAppContext) {
    let api = Scripted::new(FakeNotion::new());
    let wiki = api.inner.add_page("Team wiki");
    let files = [
        ("notes/spec.md", "# Spec\n\nHello\n".to_string()),
        ("artifacts.toml", entry("notes/spec.md", "shared")),
    ];
    let mut scene = scene(cx, api, Home::Notion(None), &files).await;
    let path = scene.notes().join("spec.md");

    let said = scene.new_page_under(&path, &wiki.url()).await;
    assert_eq!(said, "Created Notion page \"Spec\".");
    assert_eq!(scene.created().id, sidecar_page(&path));
    let parents: Vec<String> = scene
        .fake()
        .calls()
        .into_iter()
        .filter(|call| call.op == "create_page")
        .flat_map(|call| call.ids)
        .collect();
    assert_eq!(parents, [wiki.as_str().to_string()]);
}

fn sidecar_page(note: &Path) -> PageId {
    sidecar(note).page_id.parse().unwrap()
}

#[gpui::test]
async fn a_note_of_150_blocks_creates_with_100_and_appends_50(cx: &mut TestAppContext) {
    let note = long_note(150);
    let (mut scene, _root, path) = publishing(cx, &note, true).await;

    let said = scene.new_page_under(&path, "").await;
    assert_eq!(said, "Created Notion page \"Spec\".");
    assert_eq!(
        scene.api.script().sizes,
        [("create_page", 100), ("append", 50)]
    );

    let page = scene.created();
    let expected: Vec<String> = (0..150).map(|index| format!("Line {index:03}")).collect();
    assert_eq!(texts(scene.fake(), &page.id), expected, "in order");
    // The second chunk goes after the last block of the first.
    let children = scene.fake().child_ids(&BlockId::from(&page.id));
    let appends: Vec<Call> = scene
        .fake()
        .calls()
        .into_iter()
        .filter(|call| call.op == "append")
        .collect();
    assert_eq!(
        appends,
        [Call {
            op: "append",
            ids: vec![
                page.id.as_str().to_string(),
                children[99].as_str().to_string()
            ],
        }]
    );
    assert_eq!(sidecar(&path).blocks.len(), 150);
    assert!(!marker_path(&path).exists());

    let calls = scene.calls();
    assert_eq!(scene.push_and_say(&path).await, NOTHING_TO_PUSH_MESSAGE);
    assert!(scene.writes_since(calls).is_empty());
}

/// A scene whose first append fails after the page was created from a note of 150 blocks.
async fn stopped_after_create(cx: &mut TestAppContext) -> (Scene, PageId, PathBuf, String) {
    let note = long_note(150);
    let (mut scene, root, path) = publishing(cx, &note, true).await;
    scene.api.script().fail_append = Some(1);
    let said = scene.new_page_under(&path, "").await;
    (scene, root, path, said)
}

#[gpui::test]
async fn a_failure_after_create_keeps_the_marker_and_the_retry_offers_the_existing_page(
    cx: &mut TestAppContext,
) {
    let (mut scene, root, path, said) = stopped_after_create(cx).await;
    assert!(
        said.contains("Created \"Spec\" in Notion, but could not send all of the note")
            && said.contains("run notion: new page again"),
        "{said}"
    );

    // The marker says what was being created, and there is no sidecar yet.
    let marker = Marker::parse(&read(&marker_path(&path)));
    assert_eq!(
        marker,
        Some(Marker {
            parent: root.as_str().to_string(),
            title: "Spec".to_string(),
            started_at: "tick 1".to_string(),
        })
    );
    assert!(!sidecar_path(&path).exists());
    let page = scene.created();
    assert_eq!(
        texts(scene.fake(), &page.id).len(),
        100,
        "the first chunk is there"
    );

    // The retry finds the page and asks, instead of creating another.
    let seen = scene.messages.borrow().len();
    scene.start(&path);
    let asked = scene.wait_prompt().await;
    assert!(asked.contains(&link_question("Spec")), "{asked:?}");
    scene.answer("yes");
    let said = scene.wait_message_after(seen).await;
    assert_eq!(
        said,
        "Linked the existing page \"Spec\"; notion: push sends what differs."
    );
    assert_eq!(scene.creations(), 1, "no second page was created");
    assert_eq!(sidecar_page(&path), page.id);
    assert!(!marker_path(&path).exists(), "the marker is deleted");

    // The next push sends the 50 lines the page lacks.
    let said = scene.push_and_say(&path).await;
    assert!(said.contains("1 append"), "{said}");
    assert_eq!(texts(scene.fake(), &page.id).len(), 150);
    assert_eq!(scene.creations(), 1);
}

#[gpui::test]
async fn a_pull_of_a_linked_partial_page_refuses_and_keeps_the_note(cx: &mut TestAppContext) {
    let (mut scene, _root, path, _said) = stopped_after_create(cx).await;
    let note = read(&path);
    let page = scene.created();
    let seen = scene.messages.borrow().len();
    scene.start(&path);
    scene.wait_prompt().await;
    scene.answer("yes");
    scene.wait_message_after(seen).await;
    assert_eq!(
        texts(scene.fake(), &page.id).len(),
        100,
        "the page is partial"
    );

    let calls = scene.calls();
    let said = scene.pull_and_say(&path).await;
    assert!(said.contains("has local edits"), "{said}");
    assert_eq!(read(&path), note, "the unsent tail is kept");
    assert!(scene.writes_since(calls).is_empty());
}

#[gpui::test]
async fn declining_the_existing_page_creates_nothing_and_keeps_the_marker(cx: &mut TestAppContext) {
    let (mut scene, _root, path, _said) = stopped_after_create(cx).await;
    let marker = read(&marker_path(&path));
    let calls = scene.calls();

    let seen = scene.messages.borrow().len();
    scene.start(&path);
    let asked = scene.wait_prompt().await;
    assert!(asked.contains(&link_question("Spec")), "{asked:?}");
    scene.answer("no");
    assert_eq!(
        scene.wait_message_after(seen).await,
        NOTHING_CREATED_MESSAGE
    );
    assert!(scene.writes_since(calls).is_empty(), "nothing was sent");
    assert_eq!(scene.creations(), 1);
    assert_eq!(read(&marker_path(&path)), marker, "the marker is kept");
    assert!(!sidecar_path(&path).exists());
}

#[gpui::test]
async fn a_definite_rejection_of_the_creation_removes_the_marker(cx: &mut TestAppContext) {
    let (mut scene, _root, path) = publishing(cx, "# Spec\n\nHello\n", true).await;
    for error in [
        ApiError::Validation("title is too long".into()),
        ApiError::NotShared,
        ApiError::Unauthorized,
        ApiError::Conflict,
    ] {
        scene.api.script().reject_create = Some(error.clone());
        let said = scene.new_page_under(&path, "").await;
        assert!(!said.starts_with("Created"), "{error}: {said}");
        assert!(!marker_path(&path).exists(), "{error}: the marker is gone");
        assert!(!sidecar_path(&path).exists());
    }
    assert_eq!(scene.creations(), 4);
    assert!(
        scene.writes_since(0).is_empty(),
        "no request reached the page"
    );

    // Nothing was left behind, so the next try is a first one: it asks for the parent again.
    let said = scene.new_page_under(&path, "").await;
    assert_eq!(said, "Created Notion page \"Spec\".");
}

#[gpui::test]
async fn a_timeout_keeps_the_marker_and_the_retry_offers_the_page_that_was_made(
    cx: &mut TestAppContext,
) {
    let (mut scene, _root, path) = publishing(cx, "# Spec\n\nHello\n", true).await;
    scene.api.script().lose_create = Some(ApiError::Network("timed out".into()));

    let said = scene.new_page_under(&path, "").await;
    assert!(
        said.contains("Could not reach Notion: timed out") && said.contains("may exist"),
        "{said}"
    );
    assert!(marker_path(&path).exists(), "the marker stays");
    assert!(!sidecar_path(&path).exists());

    let seen = scene.messages.borrow().len();
    scene.start(&path);
    let asked = scene.wait_prompt().await;
    assert!(asked.contains(&link_question("Spec")), "{asked:?}");
    scene.answer("yes");
    scene.wait_message_after(seen).await;
    assert_eq!(scene.creations(), 1, "the page that was made is linked");
    assert_eq!(sidecar_page(&path), scene.created().id);
    assert!(!marker_path(&path).exists());
}

#[gpui::test]
async fn a_server_error_keeps_the_marker_and_a_retry_that_finds_no_page_creates_one(
    cx: &mut TestAppContext,
) {
    let (mut scene, root, path) = publishing(cx, "# Spec\n\nHello\n", true).await;
    scene.api.script().reject_create = Some(ApiError::Server("503 service unavailable".into()));

    let said = scene.new_page_under(&path, "").await;
    assert!(said.contains("503 service unavailable"), "{said}");
    assert!(marker_path(&path).exists(), "the marker stays");
    assert!(scene.writes_since(0).is_empty(), "no page exists");

    // The retry looks under the marker's parent, finds nothing and creates the page there.
    let said = scene.new_page_and_say(&path).await;
    assert_eq!(said, "Created Notion page \"Spec\".");
    assert_eq!(scene.creations(), 2);
    assert_eq!(
        scene
            .fake()
            .calls()
            .iter()
            .filter(|call| call.op == "create_page")
            .flat_map(|call| call.ids.clone())
            .collect::<Vec<_>>(),
        [root.as_str().to_string()]
    );
    assert!(!marker_path(&path).exists());
    assert_eq!(sidecar_page(&path), scene.created().id);
}

#[gpui::test]
async fn a_human_only_note_answered_no_sends_nothing(cx: &mut TestAppContext) {
    let (mut scene, _root, path) = publishing(cx, "# Spec\n\nHello\n", false).await;
    let calls = scene.calls();

    let seen = scene.messages.borrow().len();
    scene.start(&path);
    let asked = scene.wait_prompt().await;
    assert!(
        asked.contains("\"Spec\" is human-only. Send it to Notion?"),
        "{asked:?}"
    );
    scene.answer("no");
    assert_eq!(scene.wait_message_after(seen).await, DECLINED_MESSAGE);
    assert_eq!(scene.calls(), calls, "not even a search was sent");
    assert_eq!(scene.creations(), 0);
    assert!(!marker_path(&path).exists());
    assert!(!sidecar_path(&path).exists());
}

#[gpui::test]
async fn a_human_only_note_answered_yes_goes_on_to_the_parent_picker(cx: &mut TestAppContext) {
    let (mut scene, _root, path) = publishing(cx, "# Spec\n\nHello\n", false).await;

    let seen = scene.messages.borrow().len();
    scene.start(&path);
    let asked = scene.wait_prompt().await;
    assert!(asked.contains("is human-only"), "{asked:?}");
    scene.answer("yes");
    assert_eq!(scene.wait_prompt().await, PARENT_PROMPT);
    scene.answer("");
    assert_eq!(
        scene.wait_message_after(seen).await,
        "Created Notion page \"Spec\"."
    );
}

#[gpui::test]
async fn a_project_that_keeps_its_docs_in_git_refuses(cx: &mut TestAppContext) {
    let api = Scripted::new(FakeNotion::new());
    let files = [
        ("notes/spec.md", "# Spec\n\nHello\n".to_string()),
        ("artifacts.toml", entry("notes/spec.md", "shared")),
    ];
    let mut scene = scene(cx, api, Home::Git, &files).await;
    let path = scene.notes().join("spec.md");

    assert_eq!(scene.new_page_and_say(&path).await, GIT_HOME_MESSAGE);
    assert_eq!(scene.calls(), 0, "nothing was requested");
    assert!(!marker_path(&path).exists());
}

#[gpui::test]
async fn an_orphan_marker_beside_a_sidecar_is_deleted_by_recovery(cx: &mut TestAppContext) {
    let (mut scene, root, path) = publishing(cx, "# Spec\n\nHello\n", true).await;
    let linked = Snapshot::new("https://www.notion.so/linked", root.as_str());
    linked.write(&sidecar_path(&path)).unwrap();
    write(
        &marker_path(&path),
        &Marker {
            parent: root.as_str().to_string(),
            title: "Spec".to_string(),
            started_at: "tick 0".to_string(),
        }
        .to_text(),
    );

    let said = scene.new_page_and_say(&path).await;
    assert_eq!(said, already_a_page_message("spec.md"));
    assert!(!marker_path(&path).exists(), "the orphan marker is deleted");
    assert!(sidecar_path(&path).exists());
    assert_eq!(scene.calls(), 0, "nothing was requested");
}

#[gpui::test]
async fn a_second_command_on_the_note_is_refused(cx: &mut TestAppContext) {
    let (mut scene, _root, path) = publishing(cx, "# Spec\n\nHello\n", true).await;
    let claim = scene.cx.update(|_, cx| {
        NotionSync::global(cx)
            .read(cx)
            .claim_document(&path, "Spec")
            .unwrap()
    });

    assert_eq!(
        scene.new_page_and_say(&path).await,
        "spec.md is already being synced."
    );
    assert_eq!(scene.calls(), 0);
    drop(claim);

    let said = scene.new_page_under(&path, "").await;
    assert_eq!(said, "Created Notion page \"Spec\".");
}

#[gpui::test]
async fn a_cancelled_picker_sends_nothing_and_leaves_no_marker(cx: &mut TestAppContext) {
    let (mut scene, _root, path) = publishing(cx, "# Spec\n\nHello\n", true).await;

    let seen = scene.messages.borrow().len();
    scene.start(&path);
    assert_eq!(scene.wait_prompt().await, PARENT_PROMPT);
    scene.cx.dispatch_action(minibuffer::Cancel);
    scene.cx.run_until_parked();
    assert_eq!(scene.wait_message_after(seen).await, DECLINED_MESSAGE);
    assert_eq!(scene.ops(), ["search_pages"]);
    assert!(!marker_path(&path).exists());
}

#[test]
fn a_marker_without_a_sidecar_is_kept_by_recovery_and_read_back() {
    let temp = TempDir::new().unwrap();
    let note = temp.path().join("spec.md");
    write(&note, "# Spec\n");
    let marker = Marker {
        parent: "a".repeat(32),
        title: "Spec".to_string(),
        started_at: "tick 1".to_string(),
    };
    write(&marker_path(&note), &marker.to_text());

    let prepared = new_page::prepare(&note).unwrap();
    assert_eq!(prepared.marker, Some(marker));
    assert!(marker_path(&note).exists(), "recovery keeps it");
    assert_eq!(prepared.markdown, "# Spec\n");
}

#[test]
fn a_marker_that_cannot_be_read_is_reported_and_kept() {
    let temp = TempDir::new().unwrap();
    let note = temp.path().join("spec.md");
    write(&note, "# Spec\n");
    write(&marker_path(&note), "not a marker");

    let error = new_page::prepare(&note).unwrap_err();
    assert!(error.contains("delete .spec.md.notion.creating"), "{error}");
    assert!(marker_path(&note).exists());
}

#[test]
fn placeholder_lines_go_out_as_plain_paragraphs() {
    let id: BlockId = "b".repeat(32).parse().unwrap();
    let link = placeholder_link("child page", "Roadmap", &id);
    let sent = new_page::requests(&format!("# Spec\n\nBefore\n\n{link}\n")).unwrap();

    assert!(sent.rest.is_empty());
    assert_eq!(sent.first.len(), 2);
    let line = &sent.first[1];
    assert_eq!(line.kind, BlockKind::Paragraph);
    assert_eq!(line.rich_text.len(), 1);
    assert_eq!(
        line.rich_text[0].href, None,
        "no link to a block of another page"
    );
    assert!(line.rich_text[0].text.contains("Roadmap"));
}

#[test]
fn the_page_title_is_the_heading_else_the_file_name() {
    let path = Path::new("/notes/spec-draft.md");
    assert_eq!(new_page::page_title("# Spec\n\nHello\n", path), "Spec");
    assert_eq!(new_page::page_title("", path), "spec-draft");
}
