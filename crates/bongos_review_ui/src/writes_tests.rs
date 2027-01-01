//! Tests of the writes to GitHub: the question asked before a reply, a resolve, an unresolve or a
//! new thread is posted, the one call made on `y`, the in-place update, the guard against a second
//! write in flight, the check after an unknown outcome and the refusal while the GitHub CLI is not
//! ready or review is off. They are run with the keys in a test window, against the fake GitHub.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use bongos_minibuffer::ReadKeyView;
use bongos_review_model::{
    Comment, FAKE_VIEWER, FakeClock, FakeGitHub, FileStatus, GhError, GhStatus, GitHub, NewThread,
    Operation, PrFile, PrKey, PullRequest, RecordedWrite, RefName, Side, StackEntry, Thread,
    ThreadState, Verdict, parse_pr_ref,
};
use editor::SelectionEffects;
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::{BoxFuture, Shared};
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, KeyBinding, TestAppContext,
    VisualTestContext, WindowHandle,
};
use language::Point;
use project::{FakeFs, Project};
use settings::{Settings as _, SettingsStore};
use theme::LoadThemes;
use workspace::{MultiWorkspace, Workspace};

use crate::diff::{BlobPair, DiffSurface, SideText};
use crate::view::ReviewView;
use crate::writes::{
    MAY_NOT_BE_POSTED, WriteTarget, is_in_flight, new_thread_prompt, not_ready_reason,
    reply_prompt, resolve_prompt,
};
use crate::{register, review};
use bongos_review::gh::{GhStatusModel, gh_client, set_gh_client, track};
use bongos_review::objects::ObjectStore;
use bongos_review::state::ViewStateStore;
use bongos_review::store::{PrData, PrSession, ReviewStore};
use bongos_review::store_fixture::{TASK, pull_request};

const HEAD: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
const BASE_TEXT: &str = "fn total() {\n    sum.round(HALF_UP)\n}\n";
const HEAD_TEXT: &str = "fn total() {\n    sum.round(HALF_EVEN)\n}\n";
const THREAD: &str = "PRRT_1";
const REPLY: &str = "Half-even is what the ledger uses";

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

/// A thread by alice on the added line 2 of `a.rs`.
fn thread() -> Thread {
    Thread {
        id: THREAD.into(),
        path: "a.rs".into(),
        line: Some(2),
        start_line: None,
        original_line: Some(2),
        side: Side::Right,
        state: ThreadState::Open,
        outdated: false,
        diff_hunk: "@@ -2 +2 @@".into(),
        comments: vec![Comment {
            id: "C1".into(),
            author: "alice".into(),
            body: "Why half-even?\nThe old code rounded up.".into(),
            created_at: "2020-01-01T10:00:00Z".into(),
            url: "https://github.com/acme/widgets/pull/2#discussion_r1".into(),
            by_viewer: false,
        }],
    }
}

fn data() -> PrData {
    PrData {
        pr: pull_request(HEAD, "main"),
        threads: vec![thread()],
        stack: Vec::new(),
        files: vec![modified("a.rs")],
        fetched_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    }
}

#[test]
fn the_question_names_the_author_the_place_and_the_first_line() {
    assert_eq!(
        reply_prompt(&thread(), "\n  Rounds like the ledger \nsecond line"),
        "Post a reply to alice on a.rs:2? “Rounds like the ledger” "
    );
    let mut outdated = thread();
    outdated.line = None;
    outdated.original_line = Some(16);
    assert!(reply_prompt(&outdated, "x").starts_with("Post a reply to alice on a.rs:16?"));
}

#[test]
fn a_cli_that_is_not_ready_gives_the_fix() {
    assert_eq!(not_ready_reason(GhStatus::Ready), None);
    let missing = not_ready_reason(GhStatus::Missing).unwrap();
    assert!(missing.contains("Install the GitHub CLI"), "{missing}");
    let logged_out = not_ready_reason(GhStatus::LoggedOut).unwrap();
    assert!(logged_out.contains("gh auth login"), "{logged_out}");
    let offline = not_ready_reason(GhStatus::Offline).unwrap();
    assert!(offline.contains("unreachable"), "{offline}");
    for reason in [missing, logged_out, offline] {
        assert!(reason.contains("`review: refresh` first"), "{reason}");
        assert!(reason.contains("Your text is kept"), "{reason}");
    }
}

/// The fake GitHub, whose writes can be held until released.
struct Held {
    inner: Arc<FakeGitHub>,
    release: Mutex<Option<Shared<oneshot::Receiver<()>>>>,
}

impl Held {
    /// `answer`, once the release was sent when one is set.
    fn held<T: Send + 'static>(
        &self,
        answer: BoxFuture<'static, Result<T, GhError>>,
    ) -> BoxFuture<'static, Result<T, GhError>> {
        match self.release.lock().unwrap().clone() {
            Some(release) => async move {
                release.await.ok();
                answer.await
            }
            .boxed(),
            None => answer,
        }
    }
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
        self.held(self.inner.reply(thread_id, body))
    }

    fn set_resolved(
        &self,
        thread_id: String,
        resolved: bool,
    ) -> BoxFuture<'static, Result<(), GhError>> {
        self.held(self.inner.set_resolved(thread_id, resolved))
    }

    fn new_thread(
        &self,
        key: PrKey,
        thread: NewThread,
    ) -> BoxFuture<'static, Result<String, GhError>> {
        self.held(self.inner.new_thread(key, thread))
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
    workspace: Entity<Workspace>,
    diff: Entity<DiffSurface>,
    session: Entity<PrSession>,
    _dir: tempfile::TempDir,
}

fn init_test(cx: &mut TestAppContext, emacs: bool) {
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
        if emacs {
            bongos_emacs::init(cx);
            cx.bind_keys([KeyBinding::new(
                "ctrl-u",
                bongos_emacs::actions::UniversalArgument,
                Some("Editor"),
            )]);
        }
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.review.get_or_insert_default().enabled = Some(true);
            });
        });
        // The default keymaps do not bind these yet, so they are bound here.
        cx.bind_keys([
            KeyBinding::new("ctrl-c r r", review::Reply, Some("Workspace")),
            KeyBinding::new("ctrl-c r s", review::ResolveThread, Some("Workspace")),
            KeyBinding::new("ctrl-c r u", review::UnresolveThread, Some("Workspace")),
            KeyBinding::new("ctrl-c r n", review::NewThread, Some("Workspace")),
            KeyBinding::new("enter", editor::actions::Newline, Some("Editor")),
            KeyBinding::new("ctrl-c ctrl-c", review::SaveInput, Some("ReviewInput")),
            KeyBinding::new("ctrl-c ctrl-k", review::CancelInput, Some("ReviewInput")),
        ]);
    });
}

/// A Review tab in a window with the diff of `a.rs` and alice's thread on its line 2, the fake
/// GitHub knowing the same thread. The diff has the focus, its cursor on line 1.
async fn rig(cx: &mut TestAppContext, emacs: bool) -> (Rig, &mut VisualTestContext) {
    init_test(cx, emacs);
    let fake = Arc::new(FakeGitHub::new());
    fake.set_threads(key(), vec![thread()]);
    let client = Arc::new(Held {
        inner: fake.clone(),
        release: Mutex::new(None),
    });
    cx.update(|cx| set_gh_client(Some(client.clone()), cx));
    let fs = FakeFs::new(cx.background_executor.clone());
    fs.insert_tree("/root", serde_json::json!({ "a.rs": "" }))
        .await;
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
    session.update(cx, |session, cx| session.set_data_for_test(data(), cx));
    let view = cx.new(|cx| {
        ReviewView::with_notes_file(
            session.clone(),
            ViewStateStore::new(dir.path().join("state")),
            clock,
            None,
            cx,
        )
    });
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx)
    });
    cx.run_until_parked();
    let diff = view.read_with(cx, |view, _| view.diff().cloned().expect("the diff"));
    let shown = diff.update_in(cx, |diff, window, cx| {
        let pair = BlobPair {
            base: SideText::Text(BASE_TEXT.to_string()),
            head: SideText::Text(HEAD_TEXT.to_string()),
        };
        diff.show_pair(modified("a.rs"), pair, window, cx)
    });
    shown.await.unwrap();
    cx.run_until_parked();
    cx.update(|window, cx| {
        let handle = diff.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    });
    (
        Rig {
            fake,
            client,
            workspace,
            diff,
            session,
            _dir: dir,
        },
        cx,
    )
}

fn prompt(rig: &Rig, cx: &mut VisualTestContext) -> Option<String> {
    rig.workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<ReadKeyView>(cx)
            .map(|view| view.read(cx).prompt_text().to_string())
    })
}

fn input_text(rig: &Rig, cx: &mut VisualTestContext) -> Option<String> {
    rig.diff.read_with(cx, |diff, cx| {
        diff.note_input().map(|input| input.read(cx).text(cx))
    })
}

fn input_error(rig: &Rig, cx: &mut VisualTestContext) -> Option<String> {
    rig.diff.read_with(cx, |diff, cx| {
        diff.note_input()
            .and_then(|input| input.read(cx).error().map(str::to_string))
    })
}

fn replies(rig: &Rig) -> usize {
    rig.fake
        .writes()
        .iter()
        .filter(|write| matches!(write, RecordedWrite::Reply { .. }))
        .count()
}

fn session_comments(rig: &Rig, cx: &mut VisualTestContext) -> Vec<Comment> {
    rig.session.read_with(cx, |session, _| {
        session.data().unwrap().threads[0].comments.clone()
    })
}

/// Opens the reply editor of the thread, types the reply and presses `C-c C-c`.
fn type_reply_and_save(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("ctrl-c r r");
    cx.run_until_parked();
    cx.simulate_input(REPLY);
    cx.simulate_keystrokes("ctrl-c ctrl-c");
    cx.run_until_parked();
}

#[gpui::test]
async fn a_reply_asks_first_and_y_posts_it_once_and_updates_the_thread(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, false).await;
    cx.simulate_keystrokes("ctrl-c r r");
    cx.run_until_parked();
    assert_eq!(
        input_text(&rig, cx),
        Some(String::new()),
        "the editor opened"
    );
    cx.simulate_input(REPLY);
    cx.simulate_keystrokes("ctrl-c ctrl-c");
    cx.run_until_parked();

    assert_eq!(
        prompt(&rig, cx).as_deref(),
        Some("Post a reply to alice on a.rs:2? “Half-even is what the ledger uses” ")
    );
    assert_eq!(replies(&rig), 0, "no call before the answer");

    cx.simulate_keystrokes("y");
    cx.run_until_parked();
    assert_eq!(
        rig.fake.writes(),
        [RecordedWrite::Reply {
            thread_id: THREAD.into(),
            body: REPLY.into(),
        }]
    );
    let comments = session_comments(&rig, cx);
    assert_eq!(comments.len(), 2, "the reply is added in place");
    assert_eq!(comments[1].body, REPLY);
    assert_eq!(comments[1].author, FAKE_VIEWER);
    assert!(input_text(&rig, cx).is_none(), "the editor closed");
    assert!(prompt(&rig, cx).is_none());
}

#[gpui::test]
async fn saving_a_reply_while_review_is_off_asks_nothing_and_keeps_the_text(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx, false).await;
    cx.simulate_keystrokes("ctrl-c r r");
    cx.run_until_parked();
    cx.simulate_input(REPLY);
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.review.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    cx.simulate_keystrokes("ctrl-c ctrl-c");
    cx.run_until_parked();

    assert!(
        prompt(&rig, cx).is_none(),
        "no question while review is off"
    );
    assert_eq!(replies(&rig), 0);
    assert_eq!(
        input_error(&rig, cx).as_deref(),
        Some(crate::actions::OFF_MESSAGE)
    );
    assert_eq!(input_text(&rig, cx).as_deref(), Some(REPLY));
    let toast = cx.update(|_, cx| cx.global::<crate::actions::LastToast>().0.clone());
    assert_eq!(toast, crate::actions::OFF_MESSAGE);
}

#[gpui::test]
async fn n_and_enter_post_nothing_and_keep_the_text(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, false).await;
    type_reply_and_save(cx);
    for answer in ["n", "enter"] {
        assert!(prompt(&rig, cx).is_some(), "asked before {answer}");
        cx.simulate_keystrokes(answer);
        cx.run_until_parked();
        assert!(prompt(&rig, cx).is_none(), "{answer} closes the question");
        assert_eq!(replies(&rig), 0, "{answer} makes no call");
        assert_eq!(input_text(&rig, cx).as_deref(), Some(REPLY), "{answer}");
        assert_eq!(session_comments(&rig, cx).len(), 1);
        // Back to the editor for the next answer.
        rig.diff.update_in(cx, |diff, window, cx| {
            let handle = diff.note_input().unwrap().read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        });
        cx.simulate_keystrokes("ctrl-c ctrl-c");
        cx.run_until_parked();
    }
}

#[gpui::test]
async fn a_second_press_while_the_reply_is_in_flight_makes_no_call(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, false).await;
    let (release, held) = oneshot::channel();
    *rig.client.release.lock().unwrap() = Some(held.shared());

    type_reply_and_save(cx);
    cx.simulate_keystrokes("y");
    cx.run_until_parked();
    let target = WriteTarget::thread(key(), THREAD);
    assert!(cx.update(|_, cx| is_in_flight(&target, cx)));

    // The focus is back in the editor; a second C-c C-c is refused before any question.
    cx.simulate_keystrokes("ctrl-c ctrl-c");
    cx.run_until_parked();
    assert!(prompt(&rig, cx).is_none(), "no second question");
    let error = input_error(&rig, cx).expect("the refusal is shown");
    assert!(error.contains("Already posting"), "{error}");

    release.send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(replies(&rig), 1, "one call");
    assert!(!cx.update(|_, cx| is_in_flight(&target, cx)));
    assert_eq!(session_comments(&rig, cx).len(), 2);
}

#[gpui::test]
async fn a_timeout_after_sending_counts_as_posted_when_the_refetch_finds_it(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx, false).await;
    rig.fake
        .fail_next_after_applying(Operation::Reply, GhError::Offline);
    type_reply_and_save(cx);
    cx.simulate_keystrokes("y");
    cx.run_until_parked();

    assert_eq!(replies(&rig), 1, "no retry");
    let comments = session_comments(&rig, cx);
    assert_eq!(comments.len(), 2, "the thread from the refetch is shown");
    assert_eq!(comments[1].body, REPLY);
    assert!(input_text(&rig, cx).is_none(), "the editor closed");
}

#[gpui::test]
async fn a_timeout_that_the_refetch_cannot_confirm_says_so_and_keeps_the_text(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx, false).await;
    rig.fake.fail_next(Operation::Reply, GhError::Offline);
    type_reply_and_save(cx);
    cx.simulate_keystrokes("y");
    cx.run_until_parked();

    assert_eq!(replies(&rig), 0);
    assert_eq!(input_error(&rig, cx).as_deref(), Some(MAY_NOT_BE_POSTED));
    assert_eq!(input_text(&rig, cx).as_deref(), Some(REPLY));
    assert_eq!(session_comments(&rig, cx).len(), 1);
    assert!(!cx.update(|_, cx| is_in_flight(&WriteTarget::thread(key(), THREAD), cx)));
}

#[gpui::test]
async fn a_server_error_that_the_refetch_cannot_confirm_is_not_called_nothing_posted(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx, false).await;
    rig.fake
        .fail_next(Operation::Reply, GhError::Other("HTTP 502".into()));
    type_reply_and_save(cx);
    cx.simulate_keystrokes("y");
    cx.run_until_parked();

    assert_eq!(replies(&rig), 0, "no retry");
    assert_eq!(input_error(&rig, cx).as_deref(), Some(MAY_NOT_BE_POSTED));
    assert_eq!(input_text(&rig, cx).as_deref(), Some(REPLY));
}

#[gpui::test]
async fn a_reply_the_cli_could_not_parse_counts_as_posted_when_the_refetch_finds_it(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx, false).await;
    rig.fake.fail_next_after_applying(
        Operation::Reply,
        GhError::Other("could not read the reply".into()),
    );
    type_reply_and_save(cx);
    cx.simulate_keystrokes("y");
    cx.run_until_parked();

    assert_eq!(replies(&rig), 1, "no retry");
    let comments = session_comments(&rig, cx);
    assert_eq!(comments.len(), 2, "the thread from the refetch is shown");
    assert_eq!(comments[1].body, REPLY);
    assert!(input_text(&rig, cx).is_none(), "the editor closed");
}

#[gpui::test]
async fn a_not_found_reply_says_nothing_was_posted_and_keeps_the_text(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, false).await;
    rig.fake.fail_next(Operation::Reply, GhError::NotFound);
    type_reply_and_save(cx);
    cx.simulate_keystrokes("y");
    cx.run_until_parked();

    assert_eq!(replies(&rig), 0);
    let error = input_error(&rig, cx).unwrap();
    assert!(
        error.contains("Nothing was posted") && error.contains("Your text is kept"),
        "{error}"
    );
    assert_eq!(input_text(&rig, cx).as_deref(), Some(REPLY));
}

/// Puts the CLI in the state `error` says, as a call that failed with it does.
async fn make_cli_not_ready(rig: &Rig, error: GhError, cx: &mut VisualTestContext) {
    rig.fake.fail_next(Operation::FetchThreads, error.clone());
    let call = cx.update(|_, cx| {
        let call = gh_client(cx).fetch_threads(key());
        track(call, cx)
    });
    call.await.ok();
    cx.run_until_parked();
    let status = cx.update(|_, cx| GhStatusModel::global(cx).read(cx).status());
    assert_eq!(status, error.status());
}

/// Puts the CLI in the state `error` says, types a reply and presses `C-c C-c`: the write is
/// refused before any question, with a message holding `fix`.
async fn refused_while(error: GhError, fix: &str, cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, false).await;
    make_cli_not_ready(&rig, error.clone(), cx).await;

    type_reply_and_save(cx);
    assert!(prompt(&rig, cx).is_none(), "no question while {error:?}");
    let shown = input_error(&rig, cx).expect("the refusal is shown");
    assert!(shown.contains(fix), "{shown}");
    assert!(shown.contains("`review: refresh` first"), "{shown}");
    assert_eq!(input_text(&rig, cx).as_deref(), Some(REPLY));
    assert_eq!(replies(&rig), 0);
}

#[gpui::test]
async fn a_logged_out_cli_refuses_before_the_question(cx: &mut TestAppContext) {
    refused_while(GhError::LoggedOut, "gh auth login", cx).await;
}

#[gpui::test]
async fn an_offline_cli_refuses_before_the_question(cx: &mut TestAppContext) {
    refused_while(GhError::Offline, "unreachable", cx).await;
}

#[gpui::test]
async fn a_prefix_argument_before_the_reply_keys_still_posts_once(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, true).await;
    cx.simulate_keystrokes("ctrl-u 4 ctrl-c r r");
    cx.run_until_parked();
    assert_eq!(
        input_text(&rig, cx),
        Some(String::new()),
        "one editor opened"
    );
    cx.simulate_input(REPLY);
    cx.simulate_keystrokes("ctrl-u 4 ctrl-c ctrl-c");
    cx.run_until_parked();
    assert!(prompt(&rig, cx).is_some(), "asked once");
    cx.simulate_keystrokes("y");
    cx.run_until_parked();
    assert_eq!(replies(&rig), 1, "posted once");
    assert!(prompt(&rig, cx).is_none(), "no second question");
    assert_eq!(session_comments(&rig, cx).len(), 2);
}

const COMMENT: &str = "Use checked arithmetic here";

fn writes_of(rig: &Rig, operation: Operation) -> Vec<RecordedWrite> {
    rig.fake
        .writes()
        .into_iter()
        .filter(|write| match write {
            RecordedWrite::Reply { .. } => operation == Operation::Reply,
            RecordedWrite::SetResolved { .. } => operation == Operation::SetResolved,
            RecordedWrite::NewThread { .. } => operation == Operation::NewThread,
            _ => false,
        })
        .collect()
}

fn session_threads(rig: &Rig, cx: &mut VisualTestContext) -> Vec<Thread> {
    rig.session
        .read_with(cx, |session, _| session.data().unwrap().threads.clone())
}

fn toast(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| {
        cx.try_global::<crate::actions::LastToast>()
            .map(|toast| toast.0.clone())
    })
}

fn disable_review(cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.review.get_or_insert_default().enabled = Some(false);
            });
        });
    });
}

/// Makes the thread resolved, in the fake GitHub and in the copy the tab shows.
fn resolve_in_place(rig: &Rig, cx: &mut VisualTestContext) {
    let mut resolved = thread();
    resolved.state = ThreadState::Resolved;
    rig.fake.set_threads(key(), vec![resolved.clone()]);
    let mut data = data();
    data.threads = vec![resolved];
    rig.session
        .update(cx, |session, cx| session.set_data_for_test(data, cx));
}

/// Selects the multibuffer range `start..end`. Rows: 0 `fn total() {`, 1 the removed line, 2 the
/// added line, 3 `}`.
fn select(rig: &Rig, start: Point, end: Point, cx: &mut VisualTestContext) {
    let editor = rig
        .diff
        .read_with(cx, |diff, cx| diff.editor.read(cx).rhs_editor().clone());
    editor.update_in(cx, |editor, window, cx| {
        editor.change_selections(SelectionEffects::default(), window, cx, |selections| {
            selections.select_ranges([start..end])
        });
    });
    cx.run_until_parked();
}

/// Opens the editor of a new thread at the selection, types the comment and presses `C-c C-c`.
fn type_comment_and_save(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("ctrl-c r n");
    cx.run_until_parked();
    cx.simulate_input(COMMENT);
    cx.simulate_keystrokes("ctrl-c ctrl-c");
    cx.run_until_parked();
}

fn region_thread(body: &str) -> NewThread {
    NewThread {
        commit: HEAD.into(),
        path: "a.rs".into(),
        line: 3,
        side: Side::Right,
        start_line: Some(2),
        body: body.into(),
    }
}

/// A thread by the viewer with `body`, as the refetch would show it.
fn viewers_thread(id: &str, body: &str, line: u32, start: Option<u32>, side: Side) -> Thread {
    let mut thread = thread();
    thread.id = id.into();
    thread.line = Some(line);
    thread.start_line = start;
    thread.side = side;
    thread.comments[0].body = body.into();
    thread.comments[0].by_viewer = true;
    thread
}

#[test]
fn the_refetch_finds_a_new_thread_only_on_the_same_side_line_and_range() {
    use crate::writes::find_new_thread;

    let new = region_thread("Same text");
    let known = vec![THREAD.to_string()];
    let find = |thread: Thread| find_new_thread(vec![thread], &new, &known).map(|found| found.id);
    assert_eq!(
        find(viewers_thread("t1", "Same text", 3, Some(2), Side::Right)),
        Some("t1".into())
    );
    for (why, other) in [
        (
            "another line",
            viewers_thread("t2", "Same text", 4, Some(2), Side::Right),
        ),
        (
            "another first line",
            viewers_thread("t3", "Same text", 3, Some(1), Side::Right),
        ),
        (
            "no range",
            viewers_thread("t4", "Same text", 3, None, Side::Right),
        ),
        (
            "another side",
            viewers_thread("t5", "Same text", 3, Some(2), Side::Left),
        ),
    ] {
        assert_eq!(find(other), None, "{why}");
    }

    // A single line: GitHub may write the first line as the line itself, or leave it out.
    let single = NewThread {
        start_line: None,
        ..region_thread("Same text")
    };
    for start in [None, Some(3)] {
        let thread = viewers_thread("t6", "Same text", 3, start, Side::Right);
        assert_eq!(
            find_new_thread(vec![thread], &single, &known).map(|found| found.id),
            Some("t6".into()),
            "{start:?}"
        );
    }
}

#[test]
fn a_region_is_inside_one_hunk_only_within_the_context_github_shows() {
    use crate::diff_notes::region_crosses_hunks;
    use crate::surface::HunkSummary;

    let hunk = |index, old: std::ops::Range<u32>, new: std::ops::Range<u32>| HunkSummary {
        index,
        old_range: old,
        new_range: new,
    };
    // Changes at 10..12 and 15..16 (gap of 3: one hunk), and 40..41 (far away).
    let hunks = [
        hunk(0, 10..12, 10..12),
        hunk(1, 15..16, 15..16),
        hunk(2, 40..41, 44..45),
    ];
    assert!(!region_crosses_hunks(&hunks, Side::Right, 10, 15));
    assert!(
        !region_crosses_hunks(&hunks, Side::Right, 7, 18),
        "context counts"
    );
    assert!(
        region_crosses_hunks(&hunks, Side::Right, 10, 44),
        "two hunks"
    );
    assert!(
        region_crosses_hunks(&hunks, Side::Right, 30, 31),
        "no hunk there"
    );
    assert!(!region_crosses_hunks(&hunks, Side::Right, 44, 44));
    // The old side has its own lines.
    assert!(!region_crosses_hunks(&hunks, Side::Left, 40, 40));
    assert!(region_crosses_hunks(&hunks, Side::Left, 15, 44));
    assert!(region_crosses_hunks(&[], Side::Right, 1, 2));
}

#[test]
fn the_questions_name_the_place_and_the_text() {
    assert_eq!(
        resolve_prompt(&thread(), true),
        "Resolve the thread by alice on a.rs:2? "
    );
    assert_eq!(
        resolve_prompt(&thread(), false),
        "Unresolve the thread by alice on a.rs:2? "
    );
    assert_eq!(
        new_thread_prompt(&region_thread("\n First line\nsecond")),
        "Start a new thread on a.rs:2-3 (new side)? “First line” "
    );
    let mut single = region_thread("x");
    single.start_line = None;
    single.side = Side::Left;
    assert_eq!(
        new_thread_prompt(&single),
        "Start a new thread on a.rs:3 (old side)? “x” "
    );
}

#[gpui::test]
async fn resolving_asks_first_and_y_makes_one_call_and_shows_the_thread_resolved(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx, false).await;
    cx.simulate_keystrokes("ctrl-c r s");
    cx.run_until_parked();
    assert_eq!(
        prompt(&rig, cx).as_deref(),
        Some("Resolve the thread by alice on a.rs:2? ")
    );
    assert!(rig.fake.writes().is_empty(), "no call before the answer");

    cx.simulate_keystrokes("y");
    cx.run_until_parked();
    assert_eq!(
        rig.fake.writes(),
        [RecordedWrite::SetResolved {
            thread_id: THREAD.into(),
            resolved: true,
        }]
    );
    assert_eq!(session_threads(&rig, cx)[0].state, ThreadState::Resolved);
    assert!(prompt(&rig, cx).is_none());
}

#[gpui::test]
async fn unresolving_asks_first_and_y_makes_one_call_and_shows_the_thread_open(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx, false).await;
    resolve_in_place(&rig, cx);
    cx.simulate_keystrokes("ctrl-c r u");
    cx.run_until_parked();
    assert_eq!(
        prompt(&rig, cx).as_deref(),
        Some("Unresolve the thread by alice on a.rs:2? ")
    );
    assert!(rig.fake.writes().is_empty(), "no call before the answer");

    cx.simulate_keystrokes("y");
    cx.run_until_parked();
    assert_eq!(
        rig.fake.writes(),
        [RecordedWrite::SetResolved {
            thread_id: THREAD.into(),
            resolved: false,
        }]
    );
    assert_eq!(session_threads(&rig, cx)[0].state, ThreadState::Open);
}

#[gpui::test]
async fn n_and_enter_make_no_resolve_call(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, false).await;
    for answer in ["n", "enter"] {
        cx.simulate_keystrokes("ctrl-c r s");
        cx.run_until_parked();
        assert!(prompt(&rig, cx).is_some(), "asked before {answer}");
        cx.simulate_keystrokes(answer);
        cx.run_until_parked();
        assert!(prompt(&rig, cx).is_none(), "{answer} closes the question");
        assert!(rig.fake.writes().is_empty(), "{answer} makes no call");
        assert_eq!(session_threads(&rig, cx)[0].state, ThreadState::Open);
    }
}

#[gpui::test]
async fn a_second_resolve_while_one_is_in_flight_makes_no_call(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, false).await;
    let (release, held) = oneshot::channel();
    *rig.client.release.lock().unwrap() = Some(held.shared());

    cx.simulate_keystrokes("ctrl-c r s");
    cx.run_until_parked();
    cx.simulate_keystrokes("y");
    cx.run_until_parked();
    let target = WriteTarget::thread(key(), THREAD);
    assert!(cx.update(|_, cx| is_in_flight(&target, cx)));

    // Neither the same command nor the opposite one asks, while the first write is in flight.
    for keys in ["ctrl-c r s", "ctrl-c r u"] {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        assert!(prompt(&rig, cx).is_none(), "no second question for {keys}");
        let shown = toast(cx).expect("the refusal is shown");
        assert!(shown.contains("Already posting"), "{shown}");
        assert!(!shown.contains("text is kept"), "{shown}");
    }

    release.send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(writes_of(&rig, Operation::SetResolved).len(), 1, "one call");
    assert!(!cx.update(|_, cx| is_in_flight(&target, cx)));
    assert_eq!(session_threads(&rig, cx)[0].state, ThreadState::Resolved);
}

#[gpui::test]
async fn a_resolve_that_timed_out_after_sending_counts_as_done_when_the_refetch_finds_it(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx, false).await;
    rig.fake
        .fail_next_after_applying(Operation::SetResolved, GhError::Offline);
    cx.simulate_keystrokes("ctrl-c r s");
    cx.run_until_parked();
    cx.simulate_keystrokes("y");
    cx.run_until_parked();

    assert_eq!(writes_of(&rig, Operation::SetResolved).len(), 1, "no retry");
    assert_eq!(session_threads(&rig, cx)[0].state, ThreadState::Resolved);
}

#[gpui::test]
async fn a_resolve_the_refetch_cannot_confirm_says_it_may_not_have_been_posted(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx, false).await;
    rig.fake.fail_next(Operation::SetResolved, GhError::Offline);
    cx.simulate_keystrokes("ctrl-c r s");
    cx.run_until_parked();
    cx.simulate_keystrokes("y");
    cx.run_until_parked();

    assert!(rig.fake.writes().is_empty(), "no retry");
    let shown = toast(cx).expect("the outcome is told");
    assert!(shown.contains("may not have been posted"), "{shown}");
    assert_eq!(session_threads(&rig, cx)[0].state, ThreadState::Open);
    assert!(!cx.update(|_, cx| is_in_flight(&WriteTarget::thread(key(), THREAD), cx)));
}

#[gpui::test]
async fn a_transient_resolve_failure_shows_the_error_and_does_not_retry(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, false).await;
    rig.fake
        .fail_next(Operation::SetResolved, GhError::NotFound);
    cx.simulate_keystrokes("ctrl-c r s");
    cx.run_until_parked();
    cx.simulate_keystrokes("y");
    cx.run_until_parked();

    assert!(rig.fake.writes().is_empty(), "no retry");
    let shown = toast(cx).expect("the error is shown");
    assert!(shown.contains("Nothing was posted"), "{shown}");
    assert_eq!(session_threads(&rig, cx)[0].state, ThreadState::Open);
}

/// Puts the CLI in the state `error` says and presses the resolve keys: refused before any
/// question, in a toast holding `fix`.
async fn resolve_refused_while(error: GhError, fix: &str, cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, false).await;
    make_cli_not_ready(&rig, error.clone(), cx).await;
    cx.simulate_keystrokes("ctrl-c r s");
    cx.run_until_parked();
    assert!(prompt(&rig, cx).is_none(), "no question while {error:?}");
    let shown = toast(cx).expect("the refusal is shown");
    assert!(shown.contains(fix), "{shown}");
    assert!(shown.contains("`review: refresh` first"), "{shown}");
    assert!(rig.fake.writes().is_empty());
}

#[gpui::test]
async fn resolving_while_logged_out_refuses_before_the_question(cx: &mut TestAppContext) {
    resolve_refused_while(GhError::LoggedOut, "gh auth login", cx).await;
}

#[gpui::test]
async fn resolving_while_offline_refuses_before_the_question(cx: &mut TestAppContext) {
    resolve_refused_while(GhError::Offline, "unreachable", cx).await;
}

#[gpui::test]
async fn the_thread_commands_refuse_while_review_is_off(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, false).await;
    disable_review(cx);
    for keys in ["ctrl-c r s", "ctrl-c r u", "ctrl-c r n"] {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        assert!(prompt(&rig, cx).is_none(), "no question for {keys}");
        assert!(input_text(&rig, cx).is_none(), "no editor for {keys}");
        assert_eq!(
            toast(cx).as_deref(),
            Some(crate::actions::OFF_MESSAGE),
            "{keys}"
        );
    }
    assert!(rig.fake.writes().is_empty());
}

#[gpui::test]
async fn a_new_thread_on_a_region_asks_first_and_y_sends_one_thread_with_its_range(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx, false).await;
    // The added line and the closing brace: lines 2 and 3 of the new side.
    select(&rig, Point::new(2, 0), Point::new(3, 1), cx);
    cx.simulate_keystrokes("ctrl-c r n");
    cx.run_until_parked();
    assert_eq!(
        input_text(&rig, cx),
        Some(String::new()),
        "the editor opened"
    );
    cx.simulate_input(COMMENT);
    cx.simulate_keystrokes("ctrl-c ctrl-c");
    cx.run_until_parked();

    assert_eq!(
        prompt(&rig, cx).as_deref(),
        Some("Start a new thread on a.rs:2-3 (new side)? “Use checked arithmetic here” ")
    );
    assert!(rig.fake.writes().is_empty(), "no call before the answer");

    cx.simulate_keystrokes("y");
    cx.run_until_parked();
    assert_eq!(
        rig.fake.writes(),
        [RecordedWrite::NewThread {
            key: key(),
            thread: region_thread(COMMENT),
        }]
    );
    let threads = session_threads(&rig, cx);
    assert_eq!(threads.len(), 2, "the new thread appears in place");
    assert_eq!(threads[1].comments[0].body, COMMENT);
    assert_eq!(threads[1].start_line, Some(2));
    assert_eq!(threads[1].line, Some(3));
    assert!(input_text(&rig, cx).is_none(), "the editor closed");
    assert!(prompt(&rig, cx).is_none());
}

#[gpui::test]
async fn a_new_thread_on_one_line_of_the_old_side_has_no_start_line(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, false).await;
    // The removed line, line 2 of the old side.
    select(&rig, Point::new(1, 3), Point::new(1, 3), cx);
    type_comment_and_save(cx);
    assert_eq!(
        prompt(&rig, cx).as_deref(),
        Some("Start a new thread on a.rs:2 (old side)? “Use checked arithmetic here” ")
    );
    cx.simulate_keystrokes("y");
    cx.run_until_parked();
    assert_eq!(
        rig.fake.writes(),
        [RecordedWrite::NewThread {
            key: key(),
            thread: NewThread {
                commit: HEAD.into(),
                path: "a.rs".into(),
                line: 2,
                side: Side::Left,
                start_line: None,
                body: COMMENT.into(),
            },
        }]
    );
    assert_eq!(session_threads(&rig, cx).len(), 2);
}

#[gpui::test]
async fn n_and_enter_send_no_new_thread_and_keep_the_text(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, false).await;
    select(&rig, Point::new(2, 3), Point::new(2, 3), cx);
    type_comment_and_save(cx);
    for answer in ["n", "enter"] {
        assert!(prompt(&rig, cx).is_some(), "asked before {answer}");
        cx.simulate_keystrokes(answer);
        cx.run_until_parked();
        assert!(prompt(&rig, cx).is_none(), "{answer} closes the question");
        assert!(rig.fake.writes().is_empty(), "{answer} makes no call");
        assert_eq!(input_text(&rig, cx).as_deref(), Some(COMMENT), "{answer}");
        assert_eq!(session_threads(&rig, cx).len(), 1);
        rig.diff.update_in(cx, |diff, window, cx| {
            let handle = diff.note_input().unwrap().read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        });
        cx.simulate_keystrokes("ctrl-c ctrl-c");
        cx.run_until_parked();
    }
}

#[gpui::test]
async fn a_second_press_while_a_new_thread_is_in_flight_makes_no_call(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, false).await;
    select(&rig, Point::new(2, 3), Point::new(2, 3), cx);
    let (release, held) = oneshot::channel();
    *rig.client.release.lock().unwrap() = Some(held.shared());

    type_comment_and_save(cx);
    cx.simulate_keystrokes("y");
    cx.run_until_parked();
    let new = NewThread {
        line: 2,
        start_line: None,
        ..region_thread(COMMENT)
    };
    let target = WriteTarget::new_thread(key(), &new);
    assert!(cx.update(|_, cx| is_in_flight(&target, cx)));

    cx.simulate_keystrokes("ctrl-c ctrl-c");
    cx.run_until_parked();
    assert!(prompt(&rig, cx).is_none(), "no second question");
    let error = input_error(&rig, cx).expect("the refusal is shown");
    assert!(error.contains("Already posting"), "{error}");

    release.send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(writes_of(&rig, Operation::NewThread).len(), 1, "one call");
    assert!(!cx.update(|_, cx| is_in_flight(&target, cx)));
    assert_eq!(session_threads(&rig, cx).len(), 2);
}

#[gpui::test]
async fn a_new_thread_that_timed_out_after_sending_counts_as_posted_when_the_refetch_finds_it(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx, false).await;
    select(&rig, Point::new(2, 3), Point::new(2, 3), cx);
    rig.fake
        .fail_next_after_applying(Operation::NewThread, GhError::Offline);
    type_comment_and_save(cx);
    cx.simulate_keystrokes("y");
    cx.run_until_parked();

    assert_eq!(writes_of(&rig, Operation::NewThread).len(), 1, "no retry");
    let threads = session_threads(&rig, cx);
    assert_eq!(threads.len(), 2, "the thread from the refetch is shown");
    assert_eq!(threads[1].comments[0].body, COMMENT);
    assert!(input_text(&rig, cx).is_none(), "the editor closed");
}

#[gpui::test]
async fn a_new_thread_the_refetch_cannot_confirm_says_so_and_keeps_the_text(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx, false).await;
    select(&rig, Point::new(2, 3), Point::new(2, 3), cx);
    rig.fake.fail_next(Operation::NewThread, GhError::Offline);
    type_comment_and_save(cx);
    cx.simulate_keystrokes("y");
    cx.run_until_parked();

    assert!(rig.fake.writes().is_empty(), "no retry");
    assert_eq!(input_error(&rig, cx).as_deref(), Some(MAY_NOT_BE_POSTED));
    assert_eq!(input_text(&rig, cx).as_deref(), Some(COMMENT));
    assert_eq!(session_threads(&rig, cx).len(), 1);
}

#[gpui::test]
async fn a_transient_new_thread_failure_shows_the_error_keeps_the_text_and_does_not_retry(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx, false).await;
    select(&rig, Point::new(2, 3), Point::new(2, 3), cx);
    rig.fake.fail_next(Operation::NewThread, GhError::NotFound);
    type_comment_and_save(cx);
    cx.simulate_keystrokes("y");
    cx.run_until_parked();

    assert!(rig.fake.writes().is_empty(), "no retry");
    let error = input_error(&rig, cx).unwrap();
    assert!(error.contains("Nothing was posted"), "{error}");
    assert_eq!(input_text(&rig, cx).as_deref(), Some(COMMENT));
}

#[gpui::test]
async fn a_new_thread_while_the_cli_is_not_ready_refuses_before_the_question(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx, false).await;
    select(&rig, Point::new(2, 3), Point::new(2, 3), cx);
    make_cli_not_ready(&rig, GhError::Offline, cx).await;
    type_comment_and_save(cx);
    assert!(prompt(&rig, cx).is_none(), "no question while offline");
    let shown = input_error(&rig, cx).expect("the refusal is shown");
    assert!(shown.contains("unreachable"), "{shown}");
    assert!(shown.contains("`review: refresh` first"), "{shown}");
    assert_eq!(input_text(&rig, cx).as_deref(), Some(COMMENT));
    assert!(rig.fake.writes().is_empty());
}

#[gpui::test]
async fn saving_a_new_thread_while_review_is_off_asks_nothing_and_keeps_the_text(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx, false).await;
    select(&rig, Point::new(2, 3), Point::new(2, 3), cx);
    cx.simulate_keystrokes("ctrl-c r n");
    cx.run_until_parked();
    cx.simulate_input(COMMENT);
    disable_review(cx);
    cx.simulate_keystrokes("ctrl-c ctrl-c");
    cx.run_until_parked();

    assert!(
        prompt(&rig, cx).is_none(),
        "no question while review is off"
    );
    assert!(rig.fake.writes().is_empty());
    assert_eq!(
        input_error(&rig, cx).as_deref(),
        Some(crate::actions::OFF_MESSAGE)
    );
    assert_eq!(input_text(&rig, cx).as_deref(), Some(COMMENT));
}
