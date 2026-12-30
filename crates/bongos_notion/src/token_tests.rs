//! Tests of the token modal and the credential store. The token is never printed: assertions
//! compare with `assert!` and carry messages that do not contain it.

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use bongos_notion_model::fake::{Call, FakeNotion};
use bongos_notion_model::snapshot::{Snapshot, sidecar_path};
use bongos_notion_model::{ApiError, NotionApi};
use credentials_provider::CredentialsProvider;
use futures::FutureExt as _;
use gpui::{AsyncApp, BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use settings::SettingsStore;
use workspace::Workspace;

use crate::actions::{LastToast, OFF_MESSAGE};
use crate::actions_tests::{dispatch, workspace_with_actions};
use crate::token::{
    CREDENTIAL_URL, CREDENTIAL_USER, ENV_VAR, NO_TOKEN_MESSAGE, SetTokenModal, Token,
    UNAVAILABLE_MESSAGE, install_client_factory, install_credentials_provider, install_env,
    token_is_set, with_token,
};

const SECRET: &str = "ntn_TESTSECRET0123456789abcdef";

type Entries = HashMap<String, (String, Vec<u8>)>;

/// An in-memory credential store that counts its writes and can refuse them.
#[derive(Default)]
pub(crate) struct FakeCredentials {
    entries: Mutex<Entries>,
    writes: AtomicUsize,
    fail_writes: AtomicBool,
}

impl FakeCredentials {
    fn stored(&self) -> Option<(String, Vec<u8>)> {
        self.entries.lock().unwrap().get(CREDENTIAL_URL).cloned()
    }

    fn is_empty(&self) -> bool {
        self.entries.lock().unwrap().is_empty()
    }
}

type Local<'a, T> = Pin<Box<dyn Future<Output = anyhow::Result<T>> + 'a>>;

impl CredentialsProvider for FakeCredentials {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        _: &'a AsyncApp,
    ) -> Local<'a, Option<(String, Vec<u8>)>> {
        async move { Ok(self.entries.lock().unwrap().get(url).cloned()) }.boxed_local()
    }

    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a [u8],
        _: &'a AsyncApp,
    ) -> Local<'a, ()> {
        async move {
            self.writes.fetch_add(1, Ordering::SeqCst);
            if self.fail_writes.load(Ordering::SeqCst) {
                anyhow::bail!("the keychain is locked");
            }
            self.entries
                .lock()
                .unwrap()
                .insert(url.to_string(), (username.to_string(), password.to_vec()));
            Ok(())
        }
        .boxed_local()
    }

    fn delete_credentials<'a>(&'a self, url: &'a str, _: &'a AsyncApp) -> Local<'a, ()> {
        async move {
            self.entries.lock().unwrap().remove(url);
            Ok(())
        }
        .boxed_local()
    }
}

struct Fixture {
    workspace: Entity<Workspace>,
    credentials: Arc<FakeCredentials>,
    fake: FakeNotion,
    /// One entry per client the factory built: whether it was built with the secret.
    built_with_secret: Arc<Mutex<Vec<bool>>>,
    env: Arc<Mutex<Option<String>>>,
}

fn set_enabled_in(cx: &mut VisualTestContext, enabled: bool) {
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.notion.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

/// A workspace with the actions, a fake credential store, an empty fake environment and, when
/// `with_client`, a factory that hands out the fake Notion.
async fn fixture_with(
    with_client: bool,
    cx: &mut TestAppContext,
) -> (Fixture, &mut VisualTestContext) {
    let (workspace, cx) = workspace_with_actions(cx).await;
    let credentials = Arc::new(FakeCredentials::default());
    let fake = FakeNotion::new();
    let built_with_secret = Arc::new(Mutex::new(Vec::new()));
    let env = Arc::new(Mutex::new(None::<String>));
    cx.update(|_, cx| {
        install_credentials_provider(credentials.clone(), cx);
        if with_client {
            let (fake, built) = (fake.clone(), built_with_secret.clone());
            install_client_factory(
                Arc::new(move |token: &Token| {
                    built.lock().unwrap().push(token.expose() == SECRET);
                    Arc::new(fake.clone()) as Arc<dyn NotionApi>
                }),
                cx,
            );
        }
        let env = env.clone();
        install_env(
            move |name| {
                (name == ENV_VAR)
                    .then(|| env.lock().unwrap().clone())
                    .flatten()
            },
            cx,
        );
    });
    set_enabled_in(cx, true);
    (
        Fixture {
            workspace,
            credentials,
            fake,
            built_with_secret,
            env,
        },
        cx,
    )
}

async fn fixture(cx: &mut TestAppContext) -> (Fixture, &mut VisualTestContext) {
    fixture_with(true, cx).await
}

fn active_modal(fixture: &Fixture, cx: &mut VisualTestContext) -> Option<Entity<SetTokenModal>> {
    fixture.workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<SetTokenModal>(cx)
    })
}

fn open_modal(fixture: &Fixture, cx: &mut VisualTestContext) -> Entity<SetTokenModal> {
    dispatch("notion::SetToken", cx);
    active_modal(fixture, cx).expect("the token modal is open")
}

fn enter_token(fixture: &Fixture, text: &str, cx: &mut VisualTestContext) {
    let modal = open_modal(fixture, cx);
    let editor = modal.read_with(cx, |modal, _| modal.editor().clone());
    editor.update_in(cx, |editor, window, cx| editor.set_text(text, window, cx));
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
}

fn last_toast(cx: &mut VisualTestContext) -> String {
    cx.update(|_, cx| cx.global::<LastToast>().0.clone())
}

fn me_calls(count: usize) -> Vec<Call> {
    vec![
        Call {
            op: "me",
            ids: Vec::new(),
        };
        count
    ]
}

async fn read_with_fixture(fixture: &Fixture, cx: &mut VisualTestContext) -> Option<Token> {
    let found = Arc::new(Mutex::new(None));
    let sink = found.clone();
    fixture.workspace.update(cx, |_, cx| {
        with_token(cx, move |_, token, _| *sink.lock().unwrap() = Some(token))
    });
    cx.run_until_parked();
    let token = found.lock().unwrap().take();
    token
}

#[gpui::test]
async fn set_token_checks_once_and_stores(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    enter_token(&fixture, &format!("  {SECRET}\n"), cx);

    assert!(
        fixture.fake.calls() == me_calls(1),
        "exactly one me request"
    );
    assert!(*fixture.built_with_secret.lock().unwrap() == vec![true]);
    let (user, bytes) = fixture.credentials.stored().expect("the token is stored");
    assert!(user == CREDENTIAL_USER);
    assert!(
        bytes == SECRET.as_bytes(),
        "the stored bytes are the trimmed token"
    );
    assert!(fixture.credentials.writes.load(Ordering::SeqCst) == 1);
    assert!(last_toast(cx) == "Notion token saved (Fake Workspace)");
    assert!(cx.update(|_, cx| token_is_set(cx)));
    assert!(active_modal(&fixture, cx).is_none(), "the modal closes");
}

#[gpui::test]
async fn a_rejected_or_failed_check_stores_nothing_and_never_toasts_the_token(
    cx: &mut TestAppContext,
) {
    let (fixture, cx) = fixture(cx).await;

    fixture.fake.fail_next(ApiError::Unauthorized);
    enter_token(&fixture, SECRET, cx);
    assert!(fixture.credentials.is_empty());
    assert!(fixture.credentials.writes.load(Ordering::SeqCst) == 0);
    assert!(last_toast(cx) == "Notion token not saved: Notion rejected the token");

    // A transient failure that quotes what was sent is redacted before it reaches the toast.
    fixture
        .fake
        .fail_next(ApiError::Network(format!("bad header Bearer {SECRET}")));
    enter_token(&fixture, SECRET, cx);
    assert!(fixture.credentials.is_empty());
    assert!(fixture.credentials.writes.load(Ordering::SeqCst) == 0);
    let toast = last_toast(cx);
    assert!(!toast.contains(SECRET), "the toast holds no token");
    assert!(toast.contains("[redacted]"));
    assert!(fixture.fake.calls() == me_calls(2), "one me per attempt");
    assert!(!cx.update(|_, cx| token_is_set(cx)));
}

#[gpui::test]
async fn a_keychain_write_failure_suggests_the_environment_and_writes_nothing(
    cx: &mut TestAppContext,
) {
    let (fixture, cx) = fixture(cx).await;
    fixture
        .credentials
        .fail_writes
        .store(true, Ordering::SeqCst);
    enter_token(&fixture, SECRET, cx);

    assert!(fixture.fake.calls() == me_calls(1));
    assert!(fixture.credentials.writes.load(Ordering::SeqCst) == 1);
    assert!(fixture.credentials.is_empty());
    assert!(
        fixture.env.lock().unwrap().is_none(),
        "the environment is untouched"
    );
    let toast = last_toast(cx);
    assert!(!toast.contains(SECRET), "the toast holds no token");
    assert!(toast.contains("NOTION_TOKEN"));
    assert!(toast.contains("the keychain is locked"));
    assert!(!cx.update(|_, cx| token_is_set(cx)));
}

#[gpui::test]
async fn an_empty_entry_makes_no_request(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    enter_token(&fixture, "   ", cx);
    assert!(fixture.fake.calls().is_empty());
    assert!(fixture.built_with_secret.lock().unwrap().is_empty());
    assert!(fixture.credentials.is_empty());
}

#[gpui::test]
async fn without_a_client_nothing_is_checked_or_stored(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture_with(false, cx).await;
    enter_token(&fixture, SECRET, cx);
    assert!(fixture.credentials.is_empty());
    assert!(fixture.fake.calls().is_empty());
    assert!(last_toast(cx) == UNAVAILABLE_MESSAGE);
}

#[gpui::test]
async fn clear_token_removes_it(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    enter_token(&fixture, SECRET, cx);
    assert!(fixture.credentials.stored().is_some());
    assert!(cx.update(|_, cx| token_is_set(cx)));

    dispatch("notion::ClearToken", cx);
    assert!(fixture.credentials.is_empty());
    assert!(last_toast(cx) == "Notion token removed");
    assert!(!cx.update(|_, cx| token_is_set(cx)));
    assert!(
        fixture.fake.calls() == me_calls(1),
        "clearing sends nothing"
    );
}

#[gpui::test]
async fn the_store_wins_over_the_environment(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    *fixture.env.lock().unwrap() = Some("ntn_FROMENV".to_string());

    // Only the environment: it is used.
    let token = read_with_fixture(&fixture, cx)
        .await
        .expect("the env token");
    assert!(token.expose() == "ntn_FROMENV");

    // The store has one too: it wins.
    enter_token(&fixture, SECRET, cx);
    let token = read_with_fixture(&fixture, cx)
        .await
        .expect("the stored token");
    assert!(token.expose() == SECRET);

    // After clear, the environment is the fallback again; a blank one is no token.
    dispatch("notion::ClearToken", cx);
    let token = read_with_fixture(&fixture, cx)
        .await
        .expect("the env token again");
    assert!(token.expose() == "ntn_FROMENV");
    *fixture.env.lock().unwrap() = Some("  ".to_string());
    assert!(read_with_fixture(&fixture, cx).await.is_none());
}

#[gpui::test]
async fn no_token_toasts_the_message_and_sends_nothing(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    assert!(read_with_fixture(&fixture, cx).await.is_none());
    assert!(last_toast(cx) == NO_TOKEN_MESSAGE);
    assert!(NO_TOKEN_MESSAGE == "No Notion token: run notion: set token, or set NOTION_TOKEN.");
    assert!(fixture.fake.calls().is_empty());
    assert!(fixture.built_with_secret.lock().unwrap().is_empty());
    assert!(!cx.update(|_, cx| token_is_set(cx)));
}

#[gpui::test]
async fn token_commands_only_say_so_while_off(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    set_enabled_in(cx, false);
    // A stored token must survive a clear while the sync is off.
    fixture.credentials.entries.lock().unwrap().insert(
        CREDENTIAL_URL.to_string(),
        (CREDENTIAL_USER.to_string(), SECRET.as_bytes().to_vec()),
    );

    dispatch("notion::SetToken", cx);
    assert!(last_toast(cx) == OFF_MESSAGE);
    assert!(active_modal(&fixture, cx).is_none(), "no modal opens");
    dispatch("notion::ClearToken", cx);
    assert!(last_toast(cx) == OFF_MESSAGE);
    assert!(fixture.credentials.stored().is_some());
    assert!(fixture.fake.calls().is_empty());
}

#[gpui::test]
async fn a_second_opening_replaces_the_first(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    let first = open_modal(&fixture, cx);
    let first_editor = first.read_with(cx, |modal, _| modal.editor().clone());
    first_editor.update_in(cx, |editor, window, cx| editor.set_text(SECRET, window, cx));

    let second = open_modal(&fixture, cx);
    assert!(second != first, "a new modal replaced the first");
    let second_editor = second.read_with(cx, |modal, _| modal.editor().clone());
    assert!(
        second_editor
            .read_with(cx, |editor, cx| editor.text(cx))
            .is_empty(),
        "the new modal starts empty"
    );

    // Confirming the replacement checks only what it holds.
    second_editor.update_in(cx, |editor, window, cx| editor.set_text(SECRET, window, cx));
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert!(fixture.fake.calls() == me_calls(1));
    assert!(active_modal(&fixture, cx).is_none());
}

#[gpui::test]
async fn the_modal_is_masked_and_cancel_leaves_nothing_behind(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    let modal = open_modal(&fixture, cx);
    let editor = modal.read_with(cx, |modal, _| modal.editor().clone());
    editor.update_in(cx, |editor, window, cx| editor.set_text(SECRET, window, cx));
    let displayed = editor.update(cx, |editor, cx| editor.display_text(cx));
    assert!(
        !displayed.contains(SECRET),
        "the editor shows the token masked"
    );
    assert!(displayed.chars().count() == SECRET.chars().count());

    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();
    assert!(
        editor
            .read_with(cx, |editor, cx| editor.text(cx))
            .is_empty()
    );
    assert!(fixture.credentials.is_empty());
    assert!(fixture.fake.calls().is_empty());
}

#[gpui::test]
async fn the_masked_modal_copies_and_kills_nothing(cx: &mut TestAppContext) {
    use editor::actions::{Copy, CopyAndTrim, Cut, CutToEndOfLine, KillRingCut};

    let (fixture, cx) = fixture(cx).await;
    let modal = open_modal(&fixture, cx);
    let editor = modal.read_with(cx, |modal, _| modal.editor().clone());
    cx.write_to_clipboard(gpui::ClipboardItem::new_string("before".to_string()));

    macro_rules! blocked {
        ($action:expr) => {{
            editor.update_in(cx, |editor, window, cx| {
                editor.set_text(SECRET, window, cx);
                editor.select_all(&editor::actions::SelectAll, window, cx);
            });
            cx.dispatch_action($action);
            cx.run_until_parked();
            let clipboard = cx.read_from_clipboard().and_then(|item| item.text());
            assert!(
                clipboard.as_deref() == Some("before"),
                "{} left the clipboard alone",
                stringify!($action)
            );
            assert!(
                editor.read_with(cx, |editor, cx| editor.text(cx)) == SECRET,
                "{} left the text alone",
                stringify!($action)
            );
        }};
    }
    blocked!(Copy);
    blocked!(CopyAndTrim);
    blocked!(Cut);
    blocked!(CutToEndOfLine {
        stop_at_newlines: false
    });
    blocked!(KillRingCut);

    // The kill ring received nothing either: a yank brings back no token.
    editor.update_in(cx, |editor, window, cx| editor.set_text("", window, cx));
    cx.dispatch_action(editor::actions::KillRingYank);
    cx.run_until_parked();
    assert!(
        editor
            .read_with(cx, |editor, cx| editor.text(cx))
            .is_empty()
    );
}

/// Records every log line of the process.
struct CaptureLog(Mutex<Vec<String>>);

impl log::Log for CaptureLog {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        self.0
            .lock()
            .unwrap()
            .push(format!("{} {}", record.target(), record.args()));
    }

    fn flush(&self) {}
}

fn capture_log() -> &'static CaptureLog {
    static LOG: OnceLock<CaptureLog> = OnceLock::new();
    let capture = LOG.get_or_init(|| CaptureLog(Mutex::new(Vec::new())));
    // Another logger installed first only makes the capture empty, never wrong.
    if log::set_logger(capture).is_ok() {
        log::set_max_level(log::LevelFilter::Trace);
    }
    capture
}

fn files_holding(dir: &Path, needle: &[u8]) -> usize {
    let mut found = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found += files_holding(&path, needle);
        } else if std::fs::read(&path)
            .unwrap()
            .windows(needle.len())
            .any(|window| window == needle)
        {
            found += 1;
        }
    }
    found
}

#[gpui::test]
async fn the_token_is_in_the_store_only(cx: &mut TestAppContext) {
    let log = capture_log();
    // The temp home stands for the project with its notes and sidecars.
    let home = tempfile::tempdir().unwrap();
    let (fixture, cx) = fixture(cx).await;

    enter_token(&fixture, SECRET, cx);
    assert!(fixture.credentials.stored().is_some());
    let note = home.path().join("docs").join("note.md");
    std::fs::create_dir_all(note.parent().unwrap()).unwrap();
    std::fs::write(&note, "# Note\n").unwrap();
    let page = fixture.fake.add_page("Note");
    Snapshot::new(page.url(), page.to_string())
        .write(&sidecar_path(&note))
        .unwrap();
    assert!(sidecar_path(&note).exists(), "a sidecar was written");

    // A failed check whose error quotes the token.
    fixture
        .fake
        .fail_next(ApiError::Server(format!("echo {SECRET}")));
    enter_token(&fixture, SECRET, cx);
    let failed = last_toast(cx);
    assert!(
        !failed.contains(SECRET),
        "the failed check's message holds no token"
    );
    dispatch("notion::ClearToken", cx);
    *fixture.env.lock().unwrap() = Some(SECRET.to_string());
    assert!(read_with_fixture(&fixture, cx).await.is_some());

    assert!(files_holding(home.path(), SECRET.as_bytes()) == 0);
    let lines = log.0.lock().unwrap().clone();
    assert!(
        lines.iter().all(|line| !line.contains(SECRET)),
        "no log line holds the token"
    );

    // The one token-holding type redacts itself in `Debug`, and its header is sensitive.
    let token = Token::new(SECRET).unwrap();
    assert!(format!("{token:?}") == "Token(<redacted>)");
    assert!(!format!("{:?}", Some(&token)).contains(SECRET));
    assert!(
        token
            .redactor()
            .redact_str(&format!("a {SECRET} b {SECRET}"))
            == "a [redacted] b [redacted]"
    );
    let header = crate::token::authorization(&token).expect("a valid header");
    assert!(header.is_sensitive());
    assert!(!format!("{header:?}").contains(SECRET));
}

#[test]
fn a_token_needs_content() {
    assert!(Token::new("").is_none());
    assert!(Token::new(" \n\t").is_none());
    assert!(Token::new(" abc ").unwrap().expose() == "abc");
}

/// With the default settings (the sync is on) a workspace that starts up, even with a token in the
/// store, makes no request to Notion: a request needs a command.
#[gpui::test]
async fn a_default_workspace_makes_no_notion_request(cx: &mut TestAppContext) {
    let (_workspace, cx) = workspace_with_actions(cx).await;
    let requests = Arc::new(AtomicUsize::new(0));
    let counter = requests.clone();
    let credentials = Arc::new(FakeCredentials::default());
    credentials.entries.lock().unwrap().insert(
        CREDENTIAL_URL.to_string(),
        (CREDENTIAL_USER.to_string(), SECRET.as_bytes().to_vec()),
    );
    cx.update(|_, cx| {
        assert!(crate::notion_enabled(cx), "the default is on");
        cx.set_http_client(http_client::FakeHttpClient::create(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            async move { anyhow::bail!("no request expected") }
        }));
        install_credentials_provider(credentials, cx);
        crate::init_client(cx);
    });
    cx.run_until_parked();
    assert!(
        requests.load(Ordering::SeqCst) == 0,
        "startup sends nothing"
    );
    assert!(
        cx.update(|_, cx| token_is_set(cx)),
        "the token was only read"
    );
}
