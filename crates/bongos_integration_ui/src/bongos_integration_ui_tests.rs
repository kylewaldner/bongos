//! Tests of the shared token modal and the check-then-store flow. The token is never printed:
//! assertions compare with `assert!` and carry messages that do not contain it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use bongos_integration_core::{Secret, SecretKind};
use bongos_integration_gpui::{ReadErrorMode, SlotSpec};
use bongos_test_window::{Options, World, app_with_window};
use credentials_provider::CredentialsProvider;
use futures::FutureExt as _;
use gpui::{AsyncApp, Entity, TestAppContext, VisualTestContext};
use workspace::Workspace;
use workspace::notifications::NotificationId;

use crate::{ModalSpec, ModalToast, TokenModal, check_and_store, show_toast, toast_in};

const SECRET: &str = "tok_TESTSECRET0123456789abcdef";

struct FakeKind;

impl SecretKind for FakeKind {
    const MARKER: &'static str = "[redacted]";
    const DEBUG: &'static str = "Token(<redacted>)";
    const PATTERNS: &'static [&'static str] = &[];
    const PATTERNS_AFTER_CONTROL: &'static [&'static str] = &[];
}

struct Fake;

impl SlotSpec for Fake {
    type Kind = FakeKind;
    type Client = ();
    const NAME: &'static str = "Fake";
    const CREDENTIAL_URL: &'static str = "https://fake.test";
    const CREDENTIAL_USER: &'static str = "bongos";
    const ENV_VAR: Option<&'static str> = None;
    const READ_ERRORS: ReadErrorMode = ReadErrorMode::Fail;
    const NOT_TEXT: &'static str = "not text";
}

impl ModalSpec for Fake {
    const TITLE: &'static str = "Fake API key";
    const PLACEHOLDER: &'static str = "Paste the fake key";
    const HINT: &'static str = "Checked with Fake, then stored";
    const KEY_CONTEXT: &'static str = "FakeTokenPrompt";
    const NOT_SAVED_PREFIX: &'static str = "Fake token not saved";
    const COULD_NOT_SAVE_PREFIX: &'static str = "Could not save the Fake token";
    const NOT_AVAILABLE: &'static str = "Fake is not available";

    fn saved(detail: &str) -> String {
        format!("Fake token saved ({detail})")
    }
}

type Token = Secret<FakeKind>;
type Local<'a, T> = Pin<Box<dyn Future<Output = anyhow::Result<T>> + 'a>>;

/// An in-memory credential store that counts its writes and can refuse them.
#[derive(Default)]
struct FakeCredentials {
    entries: Mutex<HashMap<String, (String, Vec<u8>)>>,
    writes: AtomicUsize,
    fail_writes: AtomicBool,
}

impl FakeCredentials {
    fn stored(&self) -> Option<(String, Vec<u8>)> {
        self.entries
            .lock()
            .unwrap()
            .get(Fake::CREDENTIAL_URL)
            .cloned()
    }
}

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
                // An error that quotes what it was given.
                anyhow::bail!("store refused {}", String::from_utf8_lossy(password));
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

async fn world(cx: &mut TestAppContext) -> World {
    app_with_window(cx, Options::default()).await
}

type Submitted = Rc<RefCell<Vec<String>>>;

fn open_modal(
    workspace: &Entity<Workspace>,
    submitted: &Submitted,
    cx: &mut VisualTestContext,
) -> Entity<TokenModal<Fake>> {
    let submitted = submitted.clone();
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.toggle_modal(window, cx, |window, cx| {
            TokenModal::<Fake>::new(
                Rc::new(move |token: Token, _, _| {
                    submitted.borrow_mut().push(token.expose().to_string())
                }),
                window,
                cx,
            )
        });
    });
    workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<TokenModal<Fake>>(cx)
        })
        .expect("the modal is open")
}

fn type_text(modal: &Entity<TokenModal<Fake>>, text: &str, cx: &mut VisualTestContext) {
    let editor = modal.read_with(cx, |modal, _| modal.editor().clone());
    editor.update_in(cx, |editor, window, cx| editor.set_text(text, window, cx));
}

fn modal_is_open(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> bool {
    workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<TokenModal<Fake>>(cx).is_some()
    })
}

/// Runs `check_and_store` to its end and returns the toast text.
async fn run_flow(
    credentials: &Arc<FakeCredentials>,
    check: Result<String, String>,
    cx: &mut TestAppContext,
) -> String {
    let credentials = credentials.clone();
    let token = Token::new(SECRET).unwrap();
    let task = cx.update(|cx| {
        cx.spawn(async move |cx| {
            check_and_store::<Fake>(&token, async { check }, &*credentials, cx).await
        })
    });
    task.await
}

#[gpui::test]
async fn the_modal_masks_the_input_and_shows_the_specs_texts(cx: &mut TestAppContext) {
    let mut world = world(cx).await;
    let workspace = world.workspace.clone();
    let cx = &mut world.cx;
    let submitted = Submitted::default();
    let modal = open_modal(&workspace, &submitted, cx);
    let editor = modal.read_with(cx, |modal, _| modal.editor().clone());

    let placeholder = editor.update(cx, |editor, cx| editor.placeholder_text(cx));
    assert!(placeholder.as_deref() == Some(Fake::PLACEHOLDER));
    type_text(&modal, SECRET, cx);
    cx.run_until_parked();
    let (masked, shown) = editor.update(cx, |editor, cx| {
        (editor.is_masked(cx), editor.display_text(cx))
    });
    assert!(masked, "the input is masked");
    assert!(
        !shown.contains(SECRET),
        "the displayed text hides the token"
    );
    assert!(submitted.borrow().is_empty());
}

#[gpui::test]
async fn confirm_clears_the_input_dismisses_and_submits_the_text(cx: &mut TestAppContext) {
    let mut world = world(cx).await;
    let workspace = world.workspace.clone();
    let cx = &mut world.cx;
    let submitted = Submitted::default();
    let modal = open_modal(&workspace, &submitted, cx);
    type_text(&modal, &format!("  {SECRET}\n"), cx);
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();

    assert!(*submitted.borrow() == vec![SECRET.to_string()]);
    assert!(!modal_is_open(&workspace, cx), "the modal closes");
    let editor = modal.read_with(cx, |modal, _| modal.editor().clone());
    assert!(editor.update(cx, |editor, cx| editor.text(cx)).is_empty());
}

#[gpui::test]
async fn an_empty_confirm_submits_nothing(cx: &mut TestAppContext) {
    let mut world = world(cx).await;
    let workspace = world.workspace.clone();
    let cx = &mut world.cx;
    let submitted = Submitted::default();
    let modal = open_modal(&workspace, &submitted, cx);
    type_text(&modal, "   ", cx);
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert!(submitted.borrow().is_empty());
    assert!(!modal_is_open(&workspace, cx));
}

#[gpui::test]
async fn dismissing_stores_and_submits_nothing(cx: &mut TestAppContext) {
    let mut world = world(cx).await;
    let workspace = world.workspace.clone();
    let cx = &mut world.cx;
    let submitted = Submitted::default();
    let modal = open_modal(&workspace, &submitted, cx);
    type_text(&modal, SECRET, cx);
    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();

    assert!(submitted.borrow().is_empty(), "the callback never ran");
    assert!(!modal_is_open(&workspace, cx));
    let editor = modal.read_with(cx, |modal, _| modal.editor().clone());
    assert!(editor.update(cx, |editor, cx| editor.text(cx)).is_empty());
}

#[gpui::test]
async fn an_accepted_check_is_followed_by_one_store(cx: &mut TestAppContext) {
    let credentials = Arc::new(FakeCredentials::default());
    let message = run_flow(&credentials, Ok("acme".to_string()), cx).await;

    assert!(message == "Fake token saved (acme)");
    let (user, bytes) = credentials.stored().expect("the token is stored");
    assert!(user == Fake::CREDENTIAL_USER);
    assert!(bytes == SECRET.as_bytes());
    assert!(credentials.writes.load(Ordering::SeqCst) == 1);
}

#[gpui::test]
async fn a_rejected_check_stores_nothing_and_redacts_the_toast(cx: &mut TestAppContext) {
    let credentials = Arc::new(FakeCredentials::default());
    let message = run_flow(&credentials, Err("Fake rejected the token".to_string()), cx).await;
    assert!(message == "Fake token not saved: Fake rejected the token");

    let message = run_flow(&credentials, Err(format!("bad header Bearer {SECRET}")), cx).await;
    assert!(!message.contains(SECRET), "the toast holds no token");
    assert!(message.starts_with("Fake token not saved: "));
    assert!(message.contains("[redacted]"));
    assert!(credentials.stored().is_none());
    assert!(credentials.writes.load(Ordering::SeqCst) == 0);
}

#[gpui::test]
async fn a_failed_store_toasts_the_redacted_could_not_save_text(cx: &mut TestAppContext) {
    let credentials = Arc::new(FakeCredentials::default());
    credentials.fail_writes.store(true, Ordering::SeqCst);
    let message = run_flow(&credentials, Ok("acme".to_string()), cx).await;

    assert!(message.starts_with("Could not save the Fake token: "));
    assert!(!message.contains(SECRET), "the toast holds no token");
    assert!(message.contains("[redacted]"));
    assert!(credentials.stored().is_none());
    assert!(credentials.writes.load(Ordering::SeqCst) == 1);
}

#[gpui::test]
async fn the_store_starts_only_after_the_check_ends(cx: &mut TestAppContext) {
    let credentials = Arc::new(FakeCredentials::default());
    let (release, gate) = futures::channel::oneshot::channel::<()>();
    let token = Token::new(SECRET).unwrap();
    let task = cx.update(|cx| {
        let credentials = credentials.clone();
        cx.spawn(async move |cx| {
            let check = async {
                gate.await.ok();
                Ok("acme".to_string())
            };
            check_and_store::<Fake>(&token, check, &*credentials, cx).await
        })
    });
    cx.run_until_parked();
    assert!(
        credentials.writes.load(Ordering::SeqCst) == 0,
        "the check is pending"
    );
    release.send(()).unwrap();
    assert!(task.await == "Fake token saved (acme)");
    assert!(credentials.writes.load(Ordering::SeqCst) == 1);
}

#[gpui::test]
async fn the_toast_shows_in_the_workspace(cx: &mut TestAppContext) {
    let mut world = world(cx).await;
    let workspace = world.workspace.clone();
    let cx = &mut world.cx;
    let id = NotificationId::unique::<ModalToast<Fake>>();
    let shown = |cx: &mut VisualTestContext| {
        workspace.read_with(cx, |workspace, _| {
            workspace.notification_ids().contains(&id)
        })
    };
    assert!(!shown(cx));
    workspace.update(cx, |workspace, cx| {
        show_toast::<Fake>(workspace, Fake::NOT_AVAILABLE.to_string(), cx)
    });
    assert!(shown(cx));
    let weak = workspace.downgrade();
    cx.update(|_, cx| toast_in::<Fake>(&weak, "again".to_string(), cx));
    assert!(shown(cx));
}
