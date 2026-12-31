//! Tests of `review: post note`: the question asked first, the one call made on `y`, the
//! `posting` mark written before it and the address written after it, the refusals before the
//! question, a failure returning the note to draft, and the notes a refresh finds still `posting`.
//! The keys are pressed in a test window, over the fake file system and the fake GitHub, with a
//! fake clock.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use bongos_minibuffer::ReadKeyView;
use bongos_review_model::{
    Comment, FakeClock, FakeGitHub, FileStatus, GhError, GitHub, NewThread, Note, NoteState,
    NotesDoc, Operation, PrFile, PrKey, PullRequest, RecordedWrite, RefName, Side, StackEntry,
    Thread, ThreadState, Verdict, parse_pr_ref,
};
use fs::Fs as _;
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::{BoxFuture, Shared};
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, KeyBinding, TestAppContext,
    VisualTestContext, WindowHandle,
};
use project::{FakeFs, Project};
use settings::{Settings as _, SettingsStore};
use theme::LoadThemes;
use workspace::{MultiWorkspace, Workspace};

use crate::actions::LastToast;
use crate::diff::{BlobPair, DiffSurface, SideText};
use crate::diff_notes::NOTHING_TO_POST;
use crate::view::{POSTING_INTERRUPTED, ReviewView};
use crate::writes::{MAY_NOT_BE_POSTED, posting_time};
use crate::{register, review};
use bongos_review::gh::{GhStatusModel, gh_client, set_gh_client, track};
use bongos_review::notes_file::NotesFile;
use bongos_review::objects::ObjectStore;
use bongos_review::state::ViewStateStore;
use bongos_review::store::{PrData, PrSession, ReviewStore};
use bongos_review::store_fixture::{TASK, pull_request};

const HEAD: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
const BASE_TEXT: &str = "fn total() {\n    sum.round(HALF_UP)\n}\n";
const HEAD_TEXT: &str = "fn total() {\n    sum.round(HALF_EVEN)\n}\n";
const NOTES_PATH: &str = "/notes/notes.md";
const BODY: &str = "Use half-even here.";
/// The fake clock's time, 1 700 000 000 seconds after the epoch, as a `posting` mark writes it.
const MARK_TIME: &str = "2023-11-14T22:13:20Z";

/// One note of the given `state` on the added line 2 of `a.rs`, at the head, with `body`.
fn line_note(state: &str, body: &str) -> String {
    format!(
        "# Review notes: acme/widgets#2

## Rounds half-even
file: a.rs:2, new, {HEAD}
id: n1 · by: kyle · state: {state}
```snippet
    sum.round(HALF_EVEN)
```

{body}
"
    )
}

/// One pull request note of the given `state`.
fn pr_note(state: &str) -> String {
    format!(
        "# Review notes: acme/widgets#2

## The migration needs a down step
file: pr
id: n1 · by: kyle · state: {state}

The PR adds a table but no down migration.
"
    )
}

fn key() -> PrKey {
    parse_pr_ref("acme/widgets#2").unwrap()
}

fn modified(path: &str) -> PrFile {
    PrFile {
        path: path.to_string(),
        old_path: None,
        status: FileStatus::Modified,
        added: 1,
        removed: 1,
        old_oid: "1".repeat(40),
        new_oid: "2".repeat(40),
        binary: false,
    }
}

fn data(threads: Vec<Thread>) -> PrData {
    PrData {
        pr: pull_request(HEAD, "main"),
        threads,
        stack: Vec::new(),
        files: vec![modified("a.rs")],
        fetched_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    }
}

/// A thread on the added line 2 of `a.rs` whose first comment, by the viewer, is `body`.
fn viewers_thread(body: &str, url: &str) -> Thread {
    Thread {
        id: "PRRT_9".into(),
        path: "a.rs".into(),
        line: Some(2),
        start_line: None,
        original_line: Some(2),
        side: Side::Right,
        state: ThreadState::Open,
        outdated: false,
        diff_hunk: "@@ -2 +2 @@".into(),
        comments: vec![Comment {
            id: "C9".into(),
            author: "kyle".into(),
            body: body.into(),
            created_at: "2020-01-01T10:00:00Z".into(),
            url: url.into(),
            by_viewer: true,
        }],
    }
}

/// The fake GitHub, whose new threads can be held until released.
struct Held {
    inner: Arc<FakeGitHub>,
    release: Mutex<Option<Shared<oneshot::Receiver<()>>>>,
}

impl GitHub for Held {
    fn auth_status(&self) -> BoxFuture<'static, Result<(), GhError>> {
        self.inner.auth_status()
    }

    fn fetch_pr(&self, key: PrKey) -> BoxFuture<'static, Result<PullRequest, GhError>> {
        self.inner.fetch_pr(key)
    }

    fn fetch_threads(&self, key: PrKey) -> BoxFuture<'static, Result<Vec<Thread>, GhError>> {
        self.inner.fetch_threads(key)
    }

    fn fetch_stack(
        &self,
        key: PrKey,
        base_ref: RefName,
        head_ref: RefName,
    ) -> BoxFuture<'static, Result<Vec<StackEntry>, GhError>> {
        self.inner.fetch_stack(key, base_ref, head_ref)
    }

    fn reply(
        &self,
        thread_id: String,
        body: String,
    ) -> BoxFuture<'static, Result<Comment, GhError>> {
        self.inner.reply(thread_id, body)
    }

    fn set_resolved(
        &self,
        thread_id: String,
        resolved: bool,
    ) -> BoxFuture<'static, Result<(), GhError>> {
        self.inner.set_resolved(thread_id, resolved)
    }

    fn new_thread(
        &self,
        key: PrKey,
        thread: NewThread,
    ) -> BoxFuture<'static, Result<String, GhError>> {
        let answer = self.inner.new_thread(key, thread);
        match self.release.lock().unwrap().clone() {
            Some(release) => async move {
                release.await.ok();
                answer.await
            }
            .boxed(),
            None => answer,
        }
    }

    fn pr_comment(&self, key: PrKey, body: String) -> BoxFuture<'static, Result<String, GhError>> {
        self.inner.pr_comment(key, body)
    }

    fn submit_review(
        &self,
        key: PrKey,
        commit: String,
        verdict: Verdict,
        body: String,
    ) -> BoxFuture<'static, Result<String, GhError>> {
        self.inner.submit_review(key, commit, verdict, body)
    }
}

struct Rig {
    fake: Arc<FakeGitHub>,
    client: Arc<Held>,
    fs: Arc<FakeFs>,
    workspace: Entity<Workspace>,
    diff: Entity<DiffSurface>,
    session: Entity<PrSession>,
    notes: Entity<NotesFile>,
    _dir: tempfile::TempDir,
}

fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(LoadThemes::JustBase, cx);
        language::language_settings::AllLanguageSettings::register(cx);
        editor::init(cx);
        project::project_settings::ProjectSettings::register(cx);
        project::WorktreeSettings::register(cx);
        workspace::WorkspaceSettings::register(cx);
        command_palette_hooks::init(cx);
        bongos_minibuffer::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.review.get_or_insert_default().enabled = Some(true);
            });
        });
        // The default keymaps do not bind these yet, so they are bound here.
        cx.bind_keys([
            KeyBinding::new("s", review::PostNote, Some("ReviewDiff && !ReviewInput")),
            KeyBinding::new("e", review::EditNote, Some("ReviewDiff && !ReviewInput")),
            KeyBinding::new("ctrl-c r a", review::AddNote, Some("Workspace")),
            KeyBinding::new("enter", editor::actions::Newline, Some("Editor")),
            KeyBinding::new("ctrl-c ctrl-c", review::SaveInput, Some("ReviewInput")),
            KeyBinding::new("ctrl-c ctrl-k", review::CancelInput, Some("ReviewInput")),
        ]);
    });
}

/// A Review tab in a window with the diff of `a.rs`, its notes file holding `notes`, and the fake
/// GitHub knowing no thread yet. The diff has the focus, its cursor on line 1.
async fn rig<'a>(notes: &str, cx: &'a mut TestAppContext) -> (Rig, &'a mut VisualTestContext) {
    init_test(cx);
    let fake = Arc::new(FakeGitHub::new());
    fake.set_threads(key(), Vec::new());
    let client = Arc::new(Held {
        inner: fake.clone(),
        release: Mutex::new(None),
    });
    cx.update(|cx| set_gh_client(Some(client.clone()), cx));
    let fs = FakeFs::new(cx.background_executor.clone());
    fs.insert_tree("/root", serde_json::json!({ "a.rs": "" }))
        .await;
    fs.create_dir(Path::new("/notes")).await.unwrap();
    fs.insert_file(NOTES_PATH, notes.as_bytes().to_vec()).await;
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    workspace.update(cx, |workspace, _| register(workspace));

    let dir = tempfile::tempdir().unwrap();
    let objects = ObjectStore::new("git", dir.path().join("mirror"));
    let clock = Arc::new(FakeClock::at_unix_seconds(1_700_000_000));
    let store = cx.new(|_| ReviewStore::new(objects, dir.path().join("cache"), clock.clone()));
    let session: Entity<PrSession> = store.update(cx, |store, cx| {
        store.session(TASK, key(), None, cx).unwrap()
    });
    session.update(cx, |session, cx| {
        session.set_data_for_test(data(Vec::new()), cx)
    });
    let view = cx.new(|cx| {
        ReviewView::with_notes_file(
            session.clone(),
            ViewStateStore::new(dir.path().join("state")),
            clock,
            Some(NOTES_PATH.into()),
            cx,
        )
    });
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx)
    });
    cx.run_until_parked();
    let diff = view.read_with(cx, |view, _| view.diff().cloned().expect("the diff"));
    let notes = view.read_with(cx, |view, _| view.notes().cloned().expect("the notes"));
    diff.update(cx, |diff, _| diff.set_author("kyle"));
    let shown = diff.update_in(cx, |diff, window, cx| {
        let pair = BlobPair {
            base: SideText::Text(BASE_TEXT.to_string()),
            head: SideText::Text(HEAD_TEXT.to_string()),
        };
        diff.show_pair(modified("a.rs"), pair, window, cx)
    });
    shown.await.unwrap();
    cx.run_until_parked();
    focus_diff(&diff, cx);
    (
        Rig {
            fake,
            client,
            fs,
            workspace,
            diff,
            session,
            notes,
            _dir: dir,
        },
        cx,
    )
}

fn focus_diff(diff: &Entity<DiffSurface>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let handle = diff.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    });
}

fn prompt(rig: &Rig, cx: &mut VisualTestContext) -> Option<String> {
    rig.workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<ReadKeyView>(cx)
            .map(|view| view.read(cx).prompt_text().to_string())
    })
}

fn toast(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| cx.try_global::<LastToast>().map(|toast| toast.0.clone()))
}

async fn disk_text(rig: &Rig) -> String {
    rig.fs.load(Path::new(NOTES_PATH)).await.unwrap()
}

async fn disk_note(rig: &Rig) -> Note {
    NotesDoc::parse(&disk_text(rig).await).notes()[0].clone()
}

fn press(keys: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

/// The address the fake gave the thread it made, as `fetch_threads` reads it back.
fn fake_thread_url(rig: &Rig) -> String {
    let threads = smol::block_on(rig.fake.fetch_threads(key())).unwrap();
    threads.last().expect("a new thread").comments[0]
        .url
        .clone()
}

#[test]
fn the_posting_mark_is_utc_to_the_second() {
    let at = |seconds: u64| posting_time(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds));
    assert_eq!(at(1_700_000_000), MARK_TIME);
    assert_eq!(at(0), "1970-01-01T00:00:00Z");
    assert_eq!(at(951_782_400), "2000-02-29T00:00:00Z");
    assert_eq!(at(4_102_444_799), "2099-12-31T23:59:59Z");
    let before_epoch = SystemTime::UNIX_EPOCH - Duration::from_secs(10);
    assert_eq!(posting_time(before_epoch), "1970-01-01T00:00:00Z");
}

#[gpui::test]
async fn posting_a_note_asks_first_and_y_posts_one_thread_and_records_its_url(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(&line_note("draft", BODY), cx).await;
    press("s", cx);
    assert_eq!(
        prompt(&rig, cx).as_deref(),
        Some("Post this note as a new thread on a.rs:2 (new)? “Use half-even here.” ")
    );
    assert!(rig.fake.writes().is_empty(), "no call before the answer");
    assert_eq!(
        disk_note(&rig).await.state(),
        Some(&NoteState::Draft),
        "nothing written before the answer"
    );

    press("y", cx);
    assert_eq!(
        rig.fake.writes(),
        [RecordedWrite::NewThread {
            key: key(),
            thread: NewThread {
                commit: HEAD.into(),
                path: "a.rs".into(),
                line: 2,
                side: Side::Right,
                start_line: None,
                body: BODY.into(),
            },
        }],
        "one call, with the body unchanged"
    );
    let url = fake_thread_url(&rig);
    let note = disk_note(&rig).await;
    assert_eq!(note.state(), Some(&NoteState::Posted(url.clone())));
    assert_eq!(note.body(), BODY);
    assert_eq!(toast(cx), Some(format!("Posted the note: {url}")));
    assert!(prompt(&rig, cx).is_none());
}

#[gpui::test]
async fn n_and_enter_post_nothing_and_write_nothing(cx: &mut TestAppContext) {
    let notes = line_note("draft", BODY);
    let (rig, cx) = rig(&notes, cx).await;
    for answer in ["n", "enter"] {
        press("s", cx);
        assert!(prompt(&rig, cx).is_some(), "asked before {answer}");
        press(answer, cx);
        assert!(prompt(&rig, cx).is_none(), "{answer} closes the question");
        assert!(rig.fake.writes().is_empty(), "{answer} makes no call");
        assert_eq!(disk_text(&rig).await, notes, "{answer} writes nothing");
        focus_diff(&rig.diff, cx);
    }
}

#[gpui::test]
async fn a_range_note_posts_its_first_and_last_line(cx: &mut TestAppContext) {
    let notes = line_note("draft", BODY).replace("a.rs:2,", "a.rs:1-2,");
    let (rig, cx) = rig(&notes, cx).await;
    press("s", cx);
    assert!(
        prompt(&rig, cx)
            .unwrap()
            .starts_with("Post this note as a new thread on a.rs:1-2 (new)?")
    );
    press("y", cx);
    let writes = rig.fake.writes();
    let [RecordedWrite::NewThread { thread, .. }] = writes.as_slice() else {
        panic!("one new thread: {writes:?}");
    };
    assert_eq!((thread.start_line, thread.line), (Some(1), 2));
}

#[gpui::test]
async fn a_stale_note_refuses_with_re_anchor_first(cx: &mut TestAppContext) {
    let notes = line_note("stale", BODY);
    let (rig, cx) = rig(&notes, cx).await;
    press("s", cx);
    assert!(prompt(&rig, cx).is_none(), "no question");
    let shown = toast(cx).expect("the refusal is shown");
    assert!(shown.contains("re-anchor first"), "{shown}");
    assert!(rig.fake.writes().is_empty());
    assert_eq!(disk_text(&rig).await, notes);
}

#[gpui::test]
async fn a_note_written_on_an_older_head_refuses_with_re_anchor_first(cx: &mut TestAppContext) {
    let notes = line_note("draft", BODY).replace(HEAD, "0000aaaa");
    let (rig, cx) = rig(&notes, cx).await;
    press("s", cx);
    assert!(prompt(&rig, cx).is_none(), "no question");
    let shown = toast(cx).expect("the refusal is shown");
    assert!(shown.contains("re-anchor first"), "{shown}");
    assert!(rig.fake.writes().is_empty());
}

#[gpui::test]
async fn a_posted_note_refuses_a_second_post(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&line_note("draft", BODY), cx).await;
    press("s", cx);
    press("y", cx);
    assert_eq!(rig.fake.writes().len(), 1);
    let posted = disk_text(&rig).await;

    focus_diff(&rig.diff, cx);
    press("s", cx);
    assert!(prompt(&rig, cx).is_none(), "no second question");
    let shown = toast(cx).expect("the refusal is shown");
    assert!(shown.contains("already posted"), "{shown}");
    assert_eq!(rig.fake.writes().len(), 1, "no second call");
    assert_eq!(disk_text(&rig).await, posted);
}

#[gpui::test]
async fn a_failure_returns_the_note_to_draft_with_the_error(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&line_note("draft", BODY), cx).await;
    rig.fake.fail_next(Operation::NewThread, GhError::NotFound);
    press("s", cx);
    press("y", cx);
    assert!(rig.fake.writes().is_empty());
    let note = disk_note(&rig).await;
    assert_eq!(note.state(), Some(&NoteState::Draft));
    assert_eq!(note.body(), BODY);
    let shown = toast(cx).expect("the error is shown");
    assert!(
        shown.contains("Nothing was posted") && shown.contains("draft again"),
        "{shown}"
    );
    assert!(!rig.notes.read_with(cx, |notes, _| notes.is_posting("n1")));

    // It can be posted again.
    focus_diff(&rig.diff, cx);
    press("s", cx);
    assert!(prompt(&rig, cx).is_some());
}

#[gpui::test]
async fn an_unconfirmed_timeout_returns_the_note_to_draft_and_says_check_github(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(&line_note("draft", BODY), cx).await;
    rig.fake.fail_next(Operation::NewThread, GhError::Offline);
    press("s", cx);
    press("y", cx);
    assert!(rig.fake.writes().is_empty(), "no retry");
    assert_eq!(disk_note(&rig).await.state(), Some(&NoteState::Draft));
    let shown = toast(cx).unwrap();
    assert!(shown.starts_with(MAY_NOT_BE_POSTED), "{shown}");
}

#[gpui::test]
async fn a_timeout_after_sending_counts_as_posted_when_the_refetch_finds_the_thread(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(&line_note("draft", BODY), cx).await;
    rig.fake
        .fail_next_after_applying(Operation::NewThread, GhError::Offline);
    press("s", cx);
    press("y", cx);
    assert_eq!(rig.fake.writes().len(), 1, "no retry");
    let url = fake_thread_url(&rig);
    assert_eq!(disk_note(&rig).await.state(), Some(&NoteState::Posted(url)));
}

#[gpui::test]
async fn offline_refuses_before_the_prompt(cx: &mut TestAppContext) {
    let notes = line_note("draft", BODY);
    let (rig, cx) = rig(&notes, cx).await;
    // A call says the CLI is offline.
    rig.fake
        .fail_next(Operation::FetchThreads, GhError::Offline);
    let call = cx.update(|_, cx| track(gh_client(cx).fetch_threads(key()), cx));
    call.await.ok();
    cx.run_until_parked();
    let status = cx.update(|_, cx| GhStatusModel::global(cx).read(cx).status());
    assert_eq!(status, Some(bongos_review_model::GhStatus::Offline));

    press("s", cx);
    assert!(prompt(&rig, cx).is_none(), "no question while offline");
    let shown = toast(cx).expect("the refusal is shown");
    assert!(shown.contains("unreachable"), "{shown}");
    assert!(rig.fake.writes().is_empty());
    assert_eq!(disk_text(&rig).await, notes, "no posting mark");
}

#[gpui::test]
async fn an_empty_note_is_refused_with_nothing_to_post(cx: &mut TestAppContext) {
    let notes = line_note("draft", "");
    let (rig, cx) = rig(&notes, cx).await;
    press("s", cx);
    assert!(prompt(&rig, cx).is_none());
    assert_eq!(toast(cx).as_deref(), Some(NOTHING_TO_POST));
    assert!(rig.fake.writes().is_empty());
    assert_eq!(disk_text(&rig).await, notes);
}

#[gpui::test]
async fn a_pr_note_posts_one_pull_request_comment_and_records_its_url(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&pr_note("draft"), cx).await;
    press("s", cx);
    assert_eq!(
        prompt(&rig, cx).as_deref(),
        Some(
            "Post this note as a comment on the pull request? “The PR adds a table but no down migration.” "
        )
    );
    assert!(rig.fake.writes().is_empty());
    press("y", cx);
    assert_eq!(
        rig.fake.writes(),
        [RecordedWrite::PrComment {
            key: key(),
            body: "The PR adds a table but no down migration.".into(),
        }]
    );
    let NoteState::Posted(url) = disk_note(&rig).await.state().cloned().unwrap() else {
        panic!("posted");
    };
    assert!(
        url.starts_with("https://github.com/acme/widgets/pull/2#"),
        "{url}"
    );
}

#[gpui::test]
async fn the_note_is_marked_posting_during_the_call_and_a_refresh_leaves_it(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(&line_note("draft", BODY), cx).await;
    let (release, held) = oneshot::channel();
    *rig.client.release.lock().unwrap() = Some(held.shared());
    press("s", cx);
    press("y", cx);
    assert_eq!(
        disk_note(&rig).await.state(),
        Some(&NoteState::Posting(MARK_TIME.into())),
        "marked before the answer came"
    );
    assert!(rig.notes.read_with(cx, |notes, _| notes.is_posting("n1")));

    // A refresh that does not have the thread yet leaves the running post alone.
    rig.session.update(cx, |session, cx| {
        session.set_fetched_for_test(data(Vec::new()), cx)
    });
    cx.run_until_parked();
    assert_eq!(
        disk_note(&rig).await.state(),
        Some(&NoteState::Posting(MARK_TIME.into()))
    );

    // A second `s` on the note being posted asks nothing.
    focus_diff(&rig.diff, cx);
    press("s", cx);
    assert!(prompt(&rig, cx).is_none());
    assert!(toast(cx).unwrap().contains("being posted"));

    release.send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(rig.fake.writes().len(), 1, "one call");
    let url = fake_thread_url(&rig);
    assert_eq!(disk_note(&rig).await.state(), Some(&NoteState::Posted(url)));
    assert!(!rig.notes.read_with(cx, |notes, _| notes.is_posting("n1")));
}

#[gpui::test]
async fn a_refresh_settles_a_posting_note_left_by_a_crash(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&line_note(&format!("posting {MARK_TIME}"), BODY), cx).await;
    // Data from the cache or a write is not a refresh: the mark stays.
    rig.session.update(cx, |session, cx| {
        session.set_data_for_test(data(Vec::new()), cx)
    });
    cx.run_until_parked();
    assert!(matches!(
        disk_note(&rig).await.state(),
        Some(NoteState::Posting(_))
    ));

    let url = "https://github.com/acme/widgets/pull/2#discussion_r9";
    rig.session.update(cx, |session, cx| {
        session.set_fetched_for_test(data(vec![viewers_thread(BODY, url)]), cx)
    });
    cx.run_until_parked();
    assert_eq!(
        disk_note(&rig).await.state(),
        Some(&NoteState::Posted(url.into()))
    );
    assert!(rig.fake.writes().is_empty(), "settling posts nothing");
}

#[gpui::test]
async fn a_refresh_returns_an_interrupted_pr_note_to_draft_and_says_so(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&pr_note(&format!("posting {MARK_TIME}")), cx).await;
    rig.session.update(cx, |session, cx| {
        session.set_fetched_for_test(data(Vec::new()), cx)
    });
    cx.run_until_parked();
    assert_eq!(disk_note(&rig).await.state(), Some(&NoteState::Draft));
    assert_eq!(toast(cx).as_deref(), Some(POSTING_INTERRUPTED));
    assert!(rig.fake.writes().is_empty(), "settling posts nothing");
}

#[gpui::test]
async fn draft_notes_are_never_sent_by_the_other_note_commands_or_a_refresh(
    cx: &mut TestAppContext,
) {
    let pr = pr_note("draft");
    let pr_block = pr.split_once("\n\n").unwrap().1;
    let (rig, cx) = rig(&format!("{}\n{pr_block}", line_note("draft", BODY)), cx).await;
    // Add a note, edit one, and refresh: none of them reaches GitHub.
    press("ctrl-c r a", cx);
    cx.simulate_input("Another note");
    press("ctrl-c ctrl-c", cx);
    focus_diff(&rig.diff, cx);
    press("e", cx);
    cx.simulate_input(" More.");
    press("ctrl-c ctrl-c", cx);
    rig.session.update(cx, |session, cx| {
        session.set_fetched_for_test(data(Vec::new()), cx)
    });
    cx.run_until_parked();
    assert_eq!(NotesDoc::parse(&disk_text(&rig).await).notes().len(), 3);
    assert!(rig.fake.writes().is_empty(), "{:?}", rig.fake.writes());
    assert!(prompt(&rig, cx).is_none());
}
