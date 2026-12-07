//! Tests of the writes to GitHub: the question asked before a reply is posted, the one call made
//! on `y`, the in-place update, the guard against a second write in flight, the check after an
//! unknown outcome and the refusal while the GitHub CLI is not ready. A reply is typed with the
//! keys in a test window, against the fake GitHub.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use bongos_minibuffer::ReadKeyView;
use bongos_review_model::{
    Comment, FAKE_VIEWER, FakeClock, FakeGitHub, FileStatus, GhError, GhStatus, GitHub, NewThread,
    Operation, PrFile, PrKey, PullRequest, RecordedWrite, RefName, Side, StackEntry, Thread,
    ThreadState, Verdict, parse_pr_ref,
};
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

use crate::diff::{BlobPair, DiffSurface, SideText};
use crate::gh::{GhStatusModel, gh_client, set_gh_client, track};
use crate::objects::ObjectStore;
use crate::state::ViewStateStore;
use crate::store::{PrData, PrSession, ReviewStore};
use crate::store_tests::{TASK, pull_request};
use crate::view::ReviewView;
use crate::writes::{MAY_NOT_BE_POSTED, WriteTarget, is_in_flight, not_ready_reason, reply_prompt};
use crate::{register, review};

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

/// The fake GitHub, whose replies can be held until released.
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
        let answer = self.inner.reply(thread_id, body);
        match self.release.lock().unwrap().clone() {
            Some(release) => async move {
                release.await.ok();
                answer.await
            }
            .boxed(),
            None => answer,
        }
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
        self.inner.new_thread(key, thread)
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

/// Puts the CLI in the state `error` says, types a reply and presses `C-c C-c`: the write is
/// refused before any question, with a message holding `fix`.
async fn refused_while(error: GhError, fix: &str, cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, false).await;
    // A call says what state the CLI is in.
    rig.fake.fail_next(Operation::FetchThreads, error.clone());
    let call = cx.update(|_, cx| {
        let call = gh_client(cx).fetch_threads(key());
        track(call, cx)
    });
    call.await.ok();
    cx.run_until_parked();
    let status = cx.update(|_, cx| GhStatusModel::global(cx).read(cx).status());
    assert_eq!(status, error.status());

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
