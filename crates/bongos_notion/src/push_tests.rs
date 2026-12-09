//! Tests of pushing a pulled note to its Notion page: the refusals that send nothing, the requests
//! a push sends (read from the fake's call log), what a failed request leaves behind, and the
//! picker. They run against the fake Notion and a Work store over a temporary tree; nothing reaches
//! the network or a real token, and no time is read.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ::fs::RealFs;
use bongos_minibuffer::SessionView;
use bongos_notes::NotionBridge;
use bongos_notion_model::fake::{Call, FakeNotion};
use bongos_notion_model::snapshot::{pending_path, sidecar_path};
use bongos_notion_model::{
    Annotations, ApiError, Block, BlockId, BlockKind, ChildrenPage, NewBlock, NotionApi, Page,
    PageId, RichText, Snapshot, has_local_edits, local_hash,
};
use bongos_work::{Focus, WorkDirs, WorkStore};
use bongos_work_model::layout;
use editor::Editor;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::{BorrowAppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use project::Project;
use settings::SettingsStore;
use tempfile::TempDir;
use workspace::{AppState, MinibufferRouting, MultiWorkspace, Workspace};
use zed_actions::minibuffer;

use crate::actions_tests::dispatch;
use crate::bridge::NotionBridgeImpl;
use crate::push::{self, DECLINED_MESSAGE, NOT_PULLED_MESSAGE, NOTHING_TO_PUSH_MESSAGE};
use crate::push::{REMOTE_CHANGED_MESSAGE, conflict_message};
use crate::sync::NotionSync;
use crate::token_tests::FakeCredentials;
use crate::{install_client_factory, install_credentials_provider, install_env};

const TOKEN: &str = "secret_push_test_token";
const PULLED_AT: &str = "2026-01-02T03:04:05Z";

/// The calls that change the page.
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

fn link_text(url: &str) -> String {
    format!("schema = 1\nurl = \"{url}\"\ntitle = \"Spec\"\nkind = \"page\"\n")
}

/// An `artifacts.toml` that gives `key` the visibility `visibility`.
fn entry(key: &str, visibility: &str) -> String {
    format!(
        "schema = 1\n[[artifact]]\npath = \"{key}\"\ndescription = \"The spec page\"\n\
         visibility = \"{visibility}\"\n"
    )
}

/// A Notion that answers like the fake, except that its `fail_at`-th request that changes the page
/// (counting from 1) is refused and never reaches the fake.
struct FailsNthWrite {
    inner: FakeNotion,
    writes: AtomicUsize,
    fail_at: usize,
}

impl FailsNthWrite {
    fn new(inner: FakeNotion, fail_at: usize) -> Self {
        Self {
            inner,
            writes: AtomicUsize::new(0),
            fail_at,
        }
    }

    /// Counts a request that changes the page, and says whether it is the one to refuse.
    fn refuses(&self) -> bool {
        self.writes.fetch_add(1, Ordering::SeqCst) + 1 == self.fail_at
    }
}

fn refused<T: Send + 'static>() -> BoxFuture<'static, Result<T, ApiError>> {
    futures::future::ready(Err(ApiError::Server("boom".into()))).boxed()
}

impl NotionApi for FailsNthWrite {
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
        self.inner.children(id, cursor)
    }

    fn append(
        &self,
        parent: &BlockId,
        after: Option<&BlockId>,
        blocks: Vec<NewBlock>,
    ) -> BoxFuture<'static, Result<Vec<Block>, ApiError>> {
        if self.refuses() {
            return refused();
        }
        self.inner.append(parent, after, blocks)
    }

    fn update(&self, id: &BlockId, block: NewBlock) -> BoxFuture<'static, Result<Block, ApiError>> {
        if self.refuses() {
            return refused();
        }
        self.inner.update(id, block)
    }

    fn delete(&self, id: &BlockId) -> BoxFuture<'static, Result<(), ApiError>> {
        if self.refuses() {
            return refused();
        }
        self.inner.delete(id)
    }

    fn set_title(&self, id: &PageId, title: &str) -> BoxFuture<'static, Result<(), ApiError>> {
        if self.refuses() {
            return refused();
        }
        self.inner.set_title(id, title)
    }

    fn create_page(
        &self,
        parent: &PageId,
        title: &str,
        blocks: Vec<NewBlock>,
    ) -> BoxFuture<'static, Result<Page, ApiError>> {
        self.inner.create_page(parent, title, blocks)
    }

    fn search_pages(&self, query: &str) -> BoxFuture<'static, Result<Vec<Page>, ApiError>> {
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
/// with `fake` behind the client factory and a token in the fake environment. The sync is on.
async fn scene(cx: &mut TestAppContext, fake: FakeNotion, files: &[(&str, String)]) -> Scene {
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
                crate::PULL_HOST,
                crate::PUSH_HOST,
                crate::CONFIRM_HOST,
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

    async fn wait_message_after(&mut self, seen: usize) -> String {
        let messages = self.messages.clone();
        wait_until(&mut self.cx, "a message", move |_| {
            messages.borrow().len() > seen
        })
        .await;
        self.messages.borrow()[seen].clone()
    }

    /// Pulls the link `path` with a bridge that stamps the pinned time, and returns its line.
    async fn pull_and_say(&mut self, path: &Path) -> String {
        let seen = self.messages.borrow().len();
        let bridge = NotionBridgeImpl::with_clock(Arc::new(|| PULLED_AT.to_string()));
        let (leaf, path) = (self.leaf.clone(), path.to_path_buf());
        self.cx
            .update(|window, cx| bridge.pull(&leaf, &path, window, cx));
        self.wait_message_after(seen).await
    }

    fn push(&mut self, path: &Path) {
        let bridge = NotionBridgeImpl::new();
        let (leaf, path) = (self.leaf.clone(), path.to_path_buf());
        self.cx
            .update(|window, cx| bridge.push(&leaf, &path, window, cx));
    }

    /// Pushes `path` and returns the one line it says.
    async fn push_and_say(&mut self, path: &Path) -> String {
        let seen = self.messages.borrow().len();
        self.push(path);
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

    /// Answers the open question with `answer`.
    fn answer(&mut self, answer: &str) {
        self.cx.simulate_input(answer);
        self.cx.run_until_parked();
        self.cx.dispatch_action(minibuffer::Confirm);
        self.cx.run_until_parked();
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

    /// How many calls the fake has seen so far.
    fn calls(&self) -> usize {
        self.fake.calls().len()
    }

    /// The calls since the `from`-th that changed the page.
    fn writes_since(&self, from: usize) -> Vec<Call> {
        self.fake.calls()[from..]
            .iter()
            .filter(|call| WRITES.contains(&call.op))
            .cloned()
            .collect()
    }
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn sidecar(note: &Path) -> Snapshot {
    Snapshot::read(&sidecar_path(note)).unwrap()
}

fn update_of(id: &str) -> Call {
    Call {
        op: "update",
        ids: vec![id.to_string()],
    }
}

/// A scene with the page `page` of `fake` pulled into `spec.md`; the note is shared unless
/// `shared` is false, which leaves it human-only.
async fn pulled(
    cx: &mut TestAppContext,
    fake: FakeNotion,
    page: &PageId,
    shared: bool,
) -> (Scene, PathBuf) {
    let visibility = if shared { "shared" } else { "human-only" };
    let files = [
        ("notes/spec.link.toml", link_text(&page.url())),
        ("artifacts.toml", entry("notes/spec.link.toml", visibility)),
    ];
    let mut scene = scene(cx, fake, &files).await;
    let link = scene.notes().join("spec.link.toml");
    assert_eq!(
        scene.pull_and_say(&link).await,
        "Pulled \"Spec\" into spec.md"
    );
    let note = scene.notes().join("spec.md");
    (scene, note)
}

#[gpui::test]
async fn a_merged_note_with_conflict_markers_refuses_and_sends_nothing(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Hello"]);
    let (mut scene, note) = pulled(cx, fake, &page, true).await;
    let merged = "# Spec\n\n<<<<<<< local\nHello from here\n=======\nHello from Notion\n\
                  >>>>>>> notion\n";
    fs::write(&note, merged).unwrap();
    let calls = scene.calls();
    let sidecar_before = fs::read(sidecar_path(&note)).unwrap();

    let said = scene.push_and_say(&note).await;
    assert_eq!(said, conflict_message("spec.md"));
    assert!(said.contains("conflict markers"), "{said}");
    assert_eq!(scene.calls(), calls, "nothing was requested");
    assert_eq!(read(&note), merged);
    assert_eq!(fs::read(sidecar_path(&note)).unwrap(), sidecar_before);
}

#[gpui::test]
async fn two_edited_paragraphs_make_exactly_two_updates_and_record_the_new_snapshot(
    cx: &mut TestAppContext,
) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Alpha one", "Beta two", "Gamma three"]);
    let (mut scene, note) = pulled(cx, fake, &page, true).await;
    let ids: Vec<String> = sidecar(&note)
        .blocks
        .iter()
        .map(|block| block.id.clone())
        .collect();
    let edited = "# Spec\n\nAlpha one changed\n\nBeta two\n\nGamma three changed\n";
    fs::write(&note, edited).unwrap();
    let calls = scene.calls();

    let said = scene.push_and_say(&note).await;
    assert_eq!(said, "Pushed \"Spec\": 2 updates.");
    assert_eq!(
        scene.writes_since(calls),
        [update_of(&ids[0]), update_of(&ids[2])],
        "two updates and nothing else"
    );

    // Notion has the new text, and the snapshot describes it.
    let children =
        futures::executor::block_on(scene.fake.children(&BlockId::from(&page), None)).unwrap();
    let texts: Vec<&str> = children
        .blocks
        .iter()
        .map(|block| block.rich_text[0].text.as_str())
        .collect();
    assert_eq!(
        texts,
        ["Alpha one changed", "Beta two", "Gamma three changed"]
    );
    let snapshot = sidecar(&note);
    assert_eq!(snapshot.local_hash, local_hash(edited));
    assert!(!has_local_edits(read(&note), &snapshot));
    assert_eq!(
        snapshot
            .blocks
            .iter()
            .map(|block| block.markdown.as_str())
            .collect::<Vec<_>>(),
        ["Alpha one changed", "Beta two", "Gamma three changed"]
    );
    assert_eq!(read(&note), edited, "the markdown is not rewritten");

    // The snapshot is the new base: pushing again sends nothing.
    let calls = scene.calls();
    assert_eq!(scene.push_and_say(&note).await, NOTHING_TO_PUSH_MESSAGE);
    assert!(scene.writes_since(calls).is_empty());
}

#[gpui::test]
async fn an_edit_in_notion_refuses_sends_nothing_and_opens_the_diff(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Alpha one", "Beta two"]);
    let (mut scene, note) = pulled(cx, fake, &page, true).await;
    let id: BlockId = sidecar(&note).blocks[1].id.parse().unwrap();
    futures::executor::block_on(scene.fake.update(&id, paragraph("Beta two from Notion"))).unwrap();
    fs::write(&note, "# Spec\n\nAlpha one changed\n\nBeta two\n").unwrap();
    let calls = scene.calls();
    let before = sidecar(&note);

    let said = scene.push_and_say(&note).await;
    assert_eq!(said, REMOTE_CHANGED_MESSAGE);
    assert_eq!(
        said,
        "The page changed in Notion since the pull; run notion: pull first."
    );
    assert!(scene.writes_since(calls).is_empty(), "nothing was sent");
    assert_eq!(sidecar(&note), before);

    let workspace = scene.workspace.clone();
    wait_until(&mut scene.cx, "the diff buffer", move |cx| {
        workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_item_as::<Editor>(cx)
                .is_some_and(|editor| {
                    editor.read(cx).buffer().read(cx).title(cx) == "*Notion diff: Spec*"
                })
        })
    })
    .await;
    let text = scene.workspace.read_with(&scene.cx, |workspace, cx| {
        let editor = workspace.active_item_as::<Editor>(cx).unwrap();
        editor.read(cx).text(cx)
    });
    assert!(text.contains("Beta two from Notion"), "{text}");
    assert!(text.contains("edited: Alpha one changed"), "{text}");
}

/// A page of `Before text here`, a child page (a placeholder) and `After text here`.
fn seed_with_placeholder(fake: &FakeNotion) -> PageId {
    let page = fake.add_page("Spec");
    fake.add_blocks(
        &BlockId::from(&page),
        vec![
            paragraph("Before text here"),
            NewBlock::new(BlockKind::ChildPage),
            paragraph("After text here"),
        ],
    );
    page
}

#[gpui::test]
async fn editing_next_to_a_placeholder_leaves_the_placeholder_untouched(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed_with_placeholder(&fake);
    let (mut scene, note) = pulled(cx, fake, &page, true).await;
    let snapshot = sidecar(&note);
    assert!(snapshot.blocks[1].opaque, "the child page is a placeholder");
    let ids: Vec<String> = snapshot
        .blocks
        .iter()
        .map(|block| block.id.clone())
        .collect();
    let text = read(&note);
    let edited = text
        .replace("Before text here", "Before text edited here")
        .replace("After text here", "After text edited here");
    assert_ne!(edited, text);
    fs::write(&note, &edited).unwrap();
    let calls = scene.calls();

    let said = scene.push_and_say(&note).await;
    assert_eq!(said, "Pushed \"Spec\": 2 updates.");
    assert_eq!(
        scene.writes_since(calls),
        [update_of(&ids[0]), update_of(&ids[2])]
    );
    let remote: Vec<String> = scene
        .fake
        .child_ids(&BlockId::from(&page))
        .iter()
        .map(|id| id.to_string())
        .collect();
    assert_eq!(remote, ids, "the placeholder is still where it was");
    assert_eq!(read(&note), edited);
}

#[gpui::test]
async fn a_placeholder_missing_locally_is_kept_and_reported(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed_with_placeholder(&fake);
    let (mut scene, note) = pulled(cx, fake, &page, true).await;
    let ids: Vec<String> = sidecar(&note)
        .blocks
        .iter()
        .map(|block| block.id.clone())
        .collect();
    fs::write(
        &note,
        "# Spec\n\nBefore text edited here\n\nAfter text here\n",
    )
    .unwrap();
    let calls = scene.calls();

    let said = scene.push_and_say(&note).await;
    assert!(said.starts_with("Pushed \"Spec\": 1 update."), "{said}");
    assert!(said.contains("kept: child page:"), "{said}");
    assert_eq!(scene.writes_since(calls), [update_of(&ids[0])]);
    assert_eq!(scene.fake.child_ids(&BlockId::from(&page)).len(), 3);
}

#[gpui::test]
async fn a_placeholder_with_a_nested_child_does_not_refuse_a_push(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = fake.add_page("Spec");
    let mut bullet = NewBlock::new(BlockKind::BulletedListItem);
    bullet.rich_text = vec![RichText::plain("Bullet with a child")];
    let added = fake.add_blocks(
        &BlockId::from(&page),
        vec![
            paragraph("Before text here"),
            bullet,
            paragraph("After text here"),
        ],
    );
    fake.add_blocks(&added[1].id, vec![paragraph("Nested child")]);
    let (mut scene, note) = pulled(cx, fake, &page, true).await;
    let snapshot = sidecar(&note);
    assert!(snapshot.blocks[1].opaque, "the bullet is a placeholder");
    assert_eq!(snapshot.blocks.len(), 3, "the nested child is not recorded");
    let ids: Vec<String> = snapshot
        .blocks
        .iter()
        .map(|block| block.id.clone())
        .collect();
    let text = read(&note);
    let edited = text.replace("After text here", "After text edited here");
    assert_ne!(edited, text);
    fs::write(&note, &edited).unwrap();
    let calls = scene.calls();

    let said = scene.push_and_say(&note).await;
    assert_eq!(said, "Pushed \"Spec\": 1 update.");
    assert_eq!(scene.writes_since(calls), [update_of(&ids[2])]);
    assert_eq!(
        scene.fake.child_ids(&added[1].id).len(),
        1,
        "the nested child is untouched"
    );
}

#[gpui::test]
async fn a_human_only_note_asks_and_no_sends_nothing(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Alpha one"]);
    let (mut scene, note) = pulled(cx, fake, &page, false).await;
    fs::write(&note, "# Spec\n\nAlpha one changed\n").unwrap();
    let calls = scene.calls();

    let seen = scene.messages.borrow().len();
    scene.push(&note);
    let asked = scene.wait_prompt().await;
    assert!(
        asked.contains("\"Spec\" is human-only. Send it to Notion?"),
        "{asked:?}"
    );
    assert_eq!(
        scene.calls(),
        calls,
        "nothing is requested before the answer"
    );
    scene.answer("no");
    let said = scene.wait_message_after(seen).await;
    assert_eq!(said, DECLINED_MESSAGE);
    assert_eq!(scene.calls(), calls, "nothing was requested");
}

#[gpui::test]
async fn a_human_only_note_is_sent_after_yes(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Alpha one"]);
    let (mut scene, note) = pulled(cx, fake, &page, false).await;
    fs::write(&note, "# Spec\n\nAlpha one changed\n").unwrap();
    let calls = scene.calls();

    let seen = scene.messages.borrow().len();
    scene.push(&note);
    scene.wait_prompt().await;
    scene.answer("yes");
    let said = scene.wait_message_after(seen).await;
    assert_eq!(said, "Pushed \"Spec\": 1 update.");
    assert_eq!(scene.writes_since(calls).len(), 1);
}

#[gpui::test]
async fn a_note_without_edits_sends_nothing(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Alpha one", "Beta two"]);
    let (mut scene, note) = pulled(cx, fake, &page, true).await;
    let calls = scene.calls();

    let said = scene.push_and_say(&note).await;
    assert_eq!(said, "Nothing to push.");
    assert_eq!(said, NOTHING_TO_PUSH_MESSAGE);
    assert!(scene.writes_since(calls).is_empty());
}

#[gpui::test]
async fn a_failure_on_the_third_request_keeps_the_snapshot_and_says_to_pull(
    cx: &mut TestAppContext,
) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Alpha one", "Beta two", "Gamma three"]);
    let (mut scene, note) = pulled(cx, fake.clone(), &page, true).await;
    let ids: Vec<String> = sidecar(&note)
        .blocks
        .iter()
        .map(|block| block.id.clone())
        .collect();
    fs::write(
        &note,
        "# Spec\n\nAlpha one changed\n\nBeta two changed\n\nGamma three changed\n",
    )
    .unwrap();
    let sidecar_before = fs::read(sidecar_path(&note)).unwrap();
    scene.use_api(Arc::new(FailsNthWrite::new(fake, 3)));
    let calls = scene.calls();

    let said = scene.push_and_say(&note).await;
    let expected = push::stopped_message(
        2,
        3,
        &bongos_notion_model::Op::Update(ids[2].parse().unwrap(), paragraph("")),
        "Could not reach Notion: boom",
    );
    assert_eq!(said, expected);
    assert!(
        said.contains(&format!(
            "Push stopped at change 3 of 3 (update of block {})",
            ids[2]
        )),
        "{said}"
    );
    assert!(said.contains("run notion: pull"), "{said}");
    assert_eq!(
        scene.writes_since(calls),
        [update_of(&ids[0]), update_of(&ids[1])],
        "the first two requests went through"
    );
    assert_eq!(
        fs::read(sidecar_path(&note)).unwrap(),
        sidecar_before,
        "the snapshot is unchanged"
    );
    assert!(has_local_edits(read(&note), &sidecar(&note)));
}

#[gpui::test]
async fn a_failed_final_fetch_keeps_the_snapshot_and_says_so(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Alpha one"]);
    let (mut scene, note) = pulled(cx, fake, &page, true).await;
    fs::write(&note, "# Spec\n\nAlpha one changed\n").unwrap();
    let sidecar_before = fs::read(sidecar_path(&note)).unwrap();
    scene.use_api(Arc::new(FailsAfterWrites {
        inner: scene.fake.clone(),
        writes: AtomicUsize::new(0),
    }));

    let said = scene.push_and_say(&note).await;
    assert!(
        said.contains("could not be read back") && said.contains("The snapshot is unchanged"),
        "{said}"
    );
    assert_eq!(fs::read(sidecar_path(&note)).unwrap(), sidecar_before);
}

/// A Notion that answers like the fake until a request that changes the page has gone through,
/// and refuses every read after it.
struct FailsAfterWrites {
    inner: FakeNotion,
    writes: AtomicUsize,
}

impl FailsAfterWrites {
    fn written(&self) -> bool {
        self.writes.load(Ordering::SeqCst) > 0
    }
}

impl NotionApi for FailsAfterWrites {
    fn me(&self) -> BoxFuture<'static, Result<String, ApiError>> {
        self.inner.me()
    }

    fn page(&self, id: &PageId) -> BoxFuture<'static, Result<Page, ApiError>> {
        if self.written() {
            return refused();
        }
        self.inner.page(id)
    }

    fn children(
        &self,
        id: &BlockId,
        cursor: Option<String>,
    ) -> BoxFuture<'static, Result<ChildrenPage, ApiError>> {
        self.inner.children(id, cursor)
    }

    fn append(
        &self,
        parent: &BlockId,
        after: Option<&BlockId>,
        blocks: Vec<NewBlock>,
    ) -> BoxFuture<'static, Result<Vec<Block>, ApiError>> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        self.inner.append(parent, after, blocks)
    }

    fn update(&self, id: &BlockId, block: NewBlock) -> BoxFuture<'static, Result<Block, ApiError>> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        self.inner.update(id, block)
    }

    fn delete(&self, id: &BlockId) -> BoxFuture<'static, Result<(), ApiError>> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        self.inner.delete(id)
    }

    fn set_title(&self, id: &PageId, title: &str) -> BoxFuture<'static, Result<(), ApiError>> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        self.inner.set_title(id, title)
    }

    fn create_page(
        &self,
        parent: &PageId,
        title: &str,
        blocks: Vec<NewBlock>,
    ) -> BoxFuture<'static, Result<Page, ApiError>> {
        self.inner.create_page(parent, title, blocks)
    }

    fn search_pages(&self, query: &str) -> BoxFuture<'static, Result<Vec<Page>, ApiError>> {
        self.inner.search_pages(query)
    }
}

#[gpui::test]
async fn a_note_that_was_never_pulled_is_refused_without_a_request(cx: &mut TestAppContext) {
    let mut scene = scene(
        cx,
        FakeNotion::new(),
        &[("notes/plain.md", "# Plain\n".to_string())],
    )
    .await;
    let note = scene.notes().join("plain.md");

    let said = scene.push_and_say(&note).await;
    assert_eq!(said, "Pull or publish it first (notion: new page).");
    assert_eq!(said, NOT_PULLED_MESSAGE);
    assert!(scene.fake.calls().is_empty());
}

#[gpui::test]
async fn a_dirty_buffer_refuses_a_push_before_any_request(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Hello"]);
    let (mut scene, note) = pulled(cx, fake, &page, true).await;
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
    let calls = scene.calls();

    assert_eq!(scene.push_and_say(&note).await, "Save spec.md first.");
    assert_eq!(scene.calls(), calls, "nothing was requested");
}

#[gpui::test]
async fn a_stale_pending_snapshot_never_reaches_the_plan(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Alpha one", "Beta two"]);
    let (mut scene, note) = pulled(cx, fake, &page, true).await;
    let ids: Vec<String> = sidecar(&note)
        .blocks
        .iter()
        .map(|block| block.id.clone())
        .collect();
    // A pull that crashed before its markdown landed leaves a snapshot that describes another file.
    let mut stale = sidecar(&note);
    stale.blocks.truncate(1);
    stale.local_hash = local_hash("not the note");
    let pending = pending_path(&sidecar_path(&note));
    fs::write(&pending, stale.to_toml_string().unwrap()).unwrap();
    fs::write(&note, "# Spec\n\nAlpha one\n\nBeta two changed\n").unwrap();
    let calls = scene.calls();

    let said = scene.push_and_say(&note).await;
    assert_eq!(said, "Pushed \"Spec\": 1 update.");
    assert_eq!(scene.writes_since(calls), [update_of(&ids[1])]);
    assert!(!pending.exists(), "the stale file is gone");
}

#[gpui::test]
async fn pushing_over_notion_only_formatting_asks_and_no_sends_nothing(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = fake.add_page("Spec");
    let mut underlined = paragraph("");
    underlined.rich_text = vec![RichText {
        annotations: Annotations {
            underline: true,
            ..Annotations::default()
        },
        ..RichText::plain("Underlined words here")
    }];
    fake.add_blocks(&BlockId::from(&page), vec![underlined]);
    let (mut scene, note) = pulled(cx, fake, &page, true).await;
    assert!(sidecar(&note).blocks[0].lossy);
    fs::write(&note, "# Spec\n\nUnderlined words here and more\n").unwrap();
    let calls = scene.calls();

    let seen = scene.messages.borrow().len();
    scene.push(&note);
    let asked = scene.wait_prompt().await;
    assert!(
        asked.contains("Notion-only formatting would be replaced")
            && asked.contains("Underlined words here"),
        "{asked:?}"
    );
    scene.answer("no");
    let said = scene.wait_message_after(seen).await;
    assert_eq!(said, DECLINED_MESSAGE);
    assert!(scene.writes_since(calls).is_empty(), "nothing was sent");
}

#[gpui::test]
async fn notion_push_asks_which_pulled_note_and_pushes_it(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Alpha one"]);
    let (mut scene, note) = pulled(cx, fake, &page, true).await;
    fs::write(&note, "# Spec\n\nAlpha one changed\n").unwrap();

    dispatch("notion::Push", &mut scene.cx);
    let asked = scene.wait_prompt().await;
    assert_eq!(asked, "Push to Notion: ");
    let seen = scene.messages.borrow().len();
    scene.answer("Spec");
    assert_eq!(
        scene.wait_message_after(seen).await,
        "Pushed \"Spec\": 1 update."
    );
}

#[gpui::test]
async fn a_document_being_synced_refuses_a_push(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Alpha one"]);
    let (mut scene, note) = pulled(cx, fake, &page, true).await;
    fs::write(&note, "# Spec\n\nAlpha one changed\n").unwrap();
    let claim = scene.cx.update(|_, cx| {
        NotionSync::global(cx)
            .read(cx)
            .claim_document(&note, "Spec")
            .unwrap()
    });
    let calls = scene.calls();

    assert_eq!(
        scene.push_and_say(&note).await,
        "spec.md is already being synced."
    );
    assert_eq!(scene.calls(), calls);
    drop(claim);
    assert_eq!(
        scene.push_and_say(&note).await,
        "Pushed \"Spec\": 1 update."
    );
}

/// The blocks under `parent` as text, one line each, children indented two spaces per level.
fn outline(fake: &FakeNotion, parent: &BlockId, depth: usize, out: &mut Vec<String>) {
    let mut cursor = None;
    loop {
        let page = futures::executor::block_on(fake.children(parent, cursor)).unwrap();
        for block in page.blocks {
            let text: String = block
                .rich_text
                .iter()
                .map(|part| part.text.as_str())
                .collect();
            out.push(format!("{}{text}", "  ".repeat(depth)));
            outline(fake, &block.id, depth + 1, out);
        }
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => return,
        }
    }
}

fn page_outline(fake: &FakeNotion, page: &PageId) -> Vec<String> {
    let mut out = Vec::new();
    outline(fake, &BlockId::from(page), 0, &mut out);
    out
}

#[gpui::test]
async fn paragraphs_past_one_append_chunk_land_in_order_after_the_previous_chunk(
    cx: &mut TestAppContext,
) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Alpha one", "Beta two"]);
    let (mut scene, note) = pulled(cx, fake, &page, true).await;
    let fresh: Vec<String> = (0..105)
        .map(|index| format!("Fresh line {index:03}"))
        .collect();
    let edited = format!(
        "# Spec\n\nAlpha one\n\n{}\n\nBeta two\n",
        fresh.join("\n\n")
    );
    fs::write(&note, &edited).unwrap();
    let calls = scene.calls();

    let said = scene.push_and_say(&note).await;
    assert_eq!(said, "Pushed \"Spec\": 2 appends.");
    let mut expected = vec!["Alpha one".to_string()];
    expected.extend(fresh);
    expected.push("Beta two".to_string());
    assert_eq!(page_outline(&scene.fake, &page), expected);

    // The first chunk goes after Alpha; the second goes after the last block of the first.
    let page_id = BlockId::from(&page).as_str().to_string();
    let remote = scene.fake.child_ids(&BlockId::from(&page));
    let id = |index: usize| remote[index].as_str().to_string();
    let appends: Vec<Call> = scene
        .writes_since(calls)
        .into_iter()
        .filter(|call| call.op == "append")
        .collect();
    assert_eq!(
        appends,
        [
            Call {
                op: "append",
                ids: vec![page_id.clone(), id(0)],
            },
            Call {
                op: "append",
                ids: vec![page_id, id(100)],
            },
        ]
    );

    // The snapshot describes the page: pushing again sends nothing.
    let calls = scene.calls();
    assert_eq!(scene.push_and_say(&note).await, NOTHING_TO_PUSH_MESSAGE);
    assert!(scene.writes_since(calls).is_empty());
}

#[gpui::test]
async fn a_list_nested_deeper_than_one_append_allows_lands_under_the_right_parents(
    cx: &mut TestAppContext,
) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Intro"]);
    let (mut scene, note) = pulled(cx, fake, &page, true).await;
    let edited = "# Spec\n\nIntro\n\n\
                  - A0\n  - A1\n    - A2\n      - A3\n        - A4\n\
                  - B0\n  - B1\n    - B2\n      - B3\n";
    fs::write(&note, edited).unwrap();
    let calls = scene.calls();

    let said = scene.push_and_say(&note).await;
    assert!(said.starts_with("Pushed \"Spec\": "), "{said}");
    assert_eq!(
        page_outline(&scene.fake, &page),
        [
            "Intro",
            "A0",
            "  A1",
            "    A2",
            "      A3",
            "        A4",
            "B0",
            "  B1",
            "    B2",
            "      B3",
        ]
    );
    let appends = scene
        .writes_since(calls)
        .iter()
        .filter(|call| call.op == "append")
        .count();
    assert!(appends > 1, "the deep children were appended on their own");

    let calls = scene.calls();
    assert_eq!(scene.push_and_say(&note).await, NOTHING_TO_PUSH_MESSAGE);
    assert!(scene.writes_since(calls).is_empty());
}

#[gpui::test]
async fn moving_a_paragraph_to_the_front_recreates_it_in_the_new_place(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Alpha one", "Beta two", "Gamma three"]);
    let (mut scene, note) = pulled(cx, fake, &page, true).await;
    fs::write(&note, "# Spec\n\nGamma three\n\nAlpha one\n\nBeta two\n").unwrap();
    let calls = scene.calls();

    let said = scene.push_and_say(&note).await;
    assert!(said.starts_with("Pushed \"Spec\": "), "{said}");
    assert_eq!(
        page_outline(&scene.fake, &page),
        ["Gamma three", "Alpha one", "Beta two"]
    );
    let writes = scene.writes_since(calls);
    assert!(writes.iter().any(|call| call.op == "append"), "{writes:?}");
    assert!(writes.iter().any(|call| call.op == "delete"), "{writes:?}");

    let calls = scene.calls();
    assert_eq!(scene.push_and_say(&note).await, NOTHING_TO_PUSH_MESSAGE);
    assert!(scene.writes_since(calls).is_empty());
}

#[gpui::test]
async fn a_leftover_creating_marker_is_cleaned_up_before_a_push(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Alpha one"]);
    let (mut scene, note) = pulled(cx, fake, &page, true).await;
    let marker = bongos_notion_model::SnapshotPaths::for_note(&note).creating;
    fs::write(&marker, "").unwrap();
    fs::write(&note, "# Spec\n\nAlpha one changed\n").unwrap();

    let said = scene.push_and_say(&note).await;
    assert_eq!(said, "Pushed \"Spec\": 1 update.");
    assert!(!marker.exists(), "recovery removed the marker");
}

#[gpui::test]
async fn a_title_changed_in_notion_refuses_and_is_not_overwritten(cx: &mut TestAppContext) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Alpha one"]);
    let (mut scene, note) = pulled(cx, fake, &page, true).await;
    futures::executor::block_on(scene.fake.set_title(&page, "Spec renamed in Notion")).unwrap();
    fs::write(&note, "# Spec\n\nAlpha one changed\n").unwrap();
    let calls = scene.calls();
    let before = sidecar(&note);

    let said = scene.push_and_say(&note).await;
    assert_eq!(said, REMOTE_CHANGED_MESSAGE);
    assert!(scene.writes_since(calls).is_empty(), "nothing was sent");
    assert_eq!(sidecar(&note), before);

    let workspace = scene.workspace.clone();
    wait_until(&mut scene.cx, "the diff buffer", move |cx| {
        workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_item_as::<Editor>(cx)
                .is_some_and(|editor| {
                    editor.read(cx).buffer().read(cx).title(cx) == "*Notion diff: Spec*"
                })
        })
    })
    .await;
    let text = scene.workspace.read_with(&scene.cx, |workspace, cx| {
        let editor = workspace.active_item_as::<Editor>(cx).unwrap();
        editor.read(cx).text(cx)
    });
    assert!(
        text.contains("remote title\n  Spec renamed in Notion"),
        "{text}"
    );
    assert!(text.contains("edited: Alpha one changed"), "{text}");
}
