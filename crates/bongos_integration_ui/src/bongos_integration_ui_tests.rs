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
use workspace::notifications::NotificationId;
use workspace::{MinibufferRouting, Workspace};

use crate::{
    ModalSpec, ModalToast, StoreOutcome, TokenModal, check_and_store, show_toast, toast_in,
};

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

/// Runs `check_and_store` to its end and returns its outcome.
async fn run_flow(
    credentials: &Arc<FakeCredentials>,
    check: Result<String, String>,
    cx: &mut TestAppContext,
) -> StoreOutcome {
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
async fn the_modal_masks_the_input_and_carries_the_specs_placeholder_and_key_context(
    cx: &mut TestAppContext,
) {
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

    // The focused editor sits under the modal's own key context. The title and hint are plain
    // labels the test window cannot read back as text, so they are not asserted.
    let in_context = cx.update(|window, _| {
        window
            .context_stack()
            .iter()
            .any(|context| context.contains(Fake::KEY_CONTEXT))
    });
    assert!(in_context, "the spec's key context is on the stack");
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
    let outcome = run_flow(&credentials, Ok("acme".to_string()), cx).await;

    assert!(outcome.saved);
    assert!(outcome.message == "Fake token saved (acme)");
    let (user, bytes) = credentials.stored().expect("the token is stored");
    assert!(user == Fake::CREDENTIAL_USER);
    assert!(bytes == SECRET.as_bytes());
    assert!(credentials.writes.load(Ordering::SeqCst) == 1);
}

#[gpui::test]
async fn the_saved_text_is_redacted_too(cx: &mut TestAppContext) {
    let credentials = Arc::new(FakeCredentials::default());
    let outcome = run_flow(&credentials, Ok(format!("org {SECRET}")), cx).await;
    assert!(outcome.saved);
    assert!(
        !outcome.message.contains(SECRET),
        "the toast holds no token"
    );
    assert!(outcome.message == "Fake token saved (org [redacted])");
}

#[gpui::test]
async fn a_rejected_check_stores_nothing_and_redacts_the_toast(cx: &mut TestAppContext) {
    let credentials = Arc::new(FakeCredentials::default());
    let outcome = run_flow(&credentials, Err("Fake rejected the token".to_string()), cx).await;
    assert!(!outcome.saved);
    assert!(outcome.message == "Fake token not saved: Fake rejected the token");

    let outcome = run_flow(&credentials, Err(format!("bad header Bearer {SECRET}")), cx).await;
    assert!(!outcome.saved);
    let message = outcome.message;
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
    let outcome = run_flow(&credentials, Ok("acme".to_string()), cx).await;
    assert!(!outcome.saved, "a failed write is not saved");
    let message = outcome.message;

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
    let outcome = task.await;
    assert!(outcome.saved);
    assert!(outcome.message == "Fake token saved (acme)");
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

#[gpui::test]
async fn the_toast_carries_the_given_text(cx: &mut TestAppContext) {
    let mut world = world(cx).await;
    let workspace = world.workspace.clone();
    let cx = &mut world.cx;
    // The echo-area hook sees each toast before it becomes a notification, and takes it.
    let texts: Rc<RefCell<Vec<String>>> = Rc::default();
    let seen = texts.clone();
    cx.update(|_, cx| {
        cx.default_global::<MinibufferRouting>()
            .set_toast_hook(Some(Rc::new(move |toast, _, _| {
                seen.borrow_mut().push(toast.text().to_string());
                true
            })));
    });
    workspace.update(cx, |workspace, cx| {
        show_toast::<Fake>(workspace, Fake::NOT_AVAILABLE.to_string(), cx)
    });
    let weak = workspace.downgrade();
    cx.update(|_, cx| toast_in::<Fake>(&weak, "again".to_string(), cx));
    assert!(*texts.borrow() == vec![Fake::NOT_AVAILABLE.to_string(), "again".to_string()]);
}

/// A spec whose `parse` accepts only `key:`-prefixed text and keeps what follows.
struct Prefixed;

impl SlotSpec for Prefixed {
    type Kind = FakeKind;
    type Client = ();
    const NAME: &'static str = "Prefixed";
    const CREDENTIAL_URL: &'static str = "https://prefixed.test";
    const CREDENTIAL_USER: &'static str = "bongos";
    const ENV_VAR: Option<&'static str> = None;
    const READ_ERRORS: ReadErrorMode = ReadErrorMode::Fail;
    const NOT_TEXT: &'static str = "not text";

    fn parse(text: &str) -> Option<Token> {
        Token::new(text.trim().strip_prefix("key:")?)
    }
}

impl ModalSpec for Prefixed {
    const TITLE: &'static str = "Prefixed key";
    const PLACEHOLDER: &'static str = "Paste";
    const HINT: &'static str = "hint";
    const KEY_CONTEXT: &'static str = "PrefixedTokenPrompt";
    const NOT_SAVED_PREFIX: &'static str = "not saved";
    const COULD_NOT_SAVE_PREFIX: &'static str = "could not save";
    const NOT_AVAILABLE: &'static str = "not available";

    fn saved(detail: &str) -> String {
        format!("saved {detail}")
    }
}

#[gpui::test]
async fn confirm_submits_what_the_specs_parse_returns(cx: &mut TestAppContext) {
    let mut world = world(cx).await;
    let workspace = world.workspace.clone();
    let cx = &mut world.cx;
    let submitted = Submitted::default();
    let sink = submitted.clone();
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.toggle_modal(window, cx, |window, cx| {
            TokenModal::<Prefixed>::new(
                Rc::new(move |token: Token, _, _| {
                    sink.borrow_mut().push(token.expose().to_string())
                }),
                window,
                cx,
            )
        });
    });
    let modal = workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<TokenModal<Prefixed>>(cx)
        })
        .expect("the modal is open");
    let editor = modal.read_with(cx, |modal, _| modal.editor().clone());

    // Text the spec's parse refuses submits nothing, though the default parse would take it.
    editor.update_in(cx, |editor, window, cx| editor.set_text(SECRET, window, cx));
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert!(submitted.borrow().is_empty(), "the spec's parse refused it");

    let modal = workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.toggle_modal(window, cx, |window, cx| {
                let sink = submitted.clone();
                TokenModal::<Prefixed>::new(
                    Rc::new(move |token: Token, _, _| {
                        sink.borrow_mut().push(token.expose().to_string())
                    }),
                    window,
                    cx,
                )
            });
            workspace.active_modal::<TokenModal<Prefixed>>(cx)
        })
        .expect("the modal is open again");
    let editor = modal.read_with(cx, |modal, _| modal.editor().clone());
    editor.update_in(cx, |editor, window, cx| {
        editor.set_text(format!("key:{SECRET}"), window, cx)
    });
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert!(*submitted.borrow() == vec![SECRET.to_string()]);
}

#[gpui::test]
async fn the_masked_modal_copies_and_kills_nothing(cx: &mut TestAppContext) {
    use editor::actions::{Copy, CopyAndTrim, Cut, CutToEndOfLine, KillRingCut};

    let mut world = world(cx).await;
    let workspace = world.workspace.clone();
    let cx = &mut world.cx;
    let submitted = Submitted::default();
    let modal = open_modal(&workspace, &submitted, cx);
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

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
#[gpui::test]
async fn selecting_in_the_masked_modal_leaves_the_primary_selection_alone(cx: &mut TestAppContext) {
    let mut world = world(cx).await;
    let workspace = world.workspace.clone();
    let cx = &mut world.cx;
    let submitted = Submitted::default();
    let modal = open_modal(&workspace, &submitted, cx);
    let editor = modal.read_with(cx, |modal, _| modal.editor().clone());
    cx.update(|_, cx| cx.write_to_primary(gpui::ClipboardItem::new_string("before".to_string())));

    editor.update_in(cx, |editor, window, cx| {
        editor.set_text(SECRET, window, cx);
        editor.select_all(&editor::actions::SelectAll, window, cx);
    });
    cx.run_until_parked();
    let primary = cx
        .update(|_, cx| cx.read_from_primary())
        .and_then(|item| item.text());
    assert!(
        primary.as_deref() == Some("before"),
        "a masked selection never reaches the primary selection"
    );

    // Control: the same selection in an unmasked editor is written.
    editor.update_in(cx, |editor, window, cx| {
        editor.set_masked(false, cx);
        editor.select_all(&editor::actions::SelectAll, window, cx);
    });
    cx.run_until_parked();
    let primary = cx
        .update(|_, cx| cx.read_from_primary())
        .and_then(|item| item.text());
    assert!(
        primary.as_deref() == Some(SECRET),
        "an unmasked selection is written"
    );
}
