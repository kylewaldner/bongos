//! The Linear token: a masked one-line modal, the check against Linear, and the credential store.
//!
//! `linear: set token` opens [`TokenModal`], checks what was typed with exactly one `viewer()`
//! request and, only if Linear accepts it, stores it in the credential store under
//! [`CREDENTIAL_URL`]. `linear: clear token` deletes it. [`read_token`] reads the store first and
//! then the `LINEAR_API_KEY` environment variable.
//!
//! The token never reaches a file bongos writes, a log line, a toast, the clipboard, the primary
//! selection or the kill ring: [`Token`] has no `Display` and a redacted `Debug`, every message built from an error
//! passes through the token's redactor (the HTTP client scrubs its own errors by construction, see
//! `client`), and the modal blocks copy, cut and kill while it is masked, and a masked editor
//! never writes its selection to the primary selection. The only place the
//! bytes are kept at rest is the credential store. Every command reads the token through
//! [`with_token`]; the sync learns from there whether one exists.

use std::rc::Rc;
use std::sync::Arc;

use bongos_integration_core::{Secret, SecretKind};
use bongos_integration_gpui::{CredentialSlot, ReadErrorMode, SlotSpec};
use bongos_integration_ui::{ModalSpec, check_and_store};
use bongos_linear_model::LinearApi;
use credentials_provider::CredentialsProvider;
use gpui::{App, AsyncApp, Context, WeakEntity, Window};
use workspace::Workspace;

use crate::actions::show_toast;
use crate::sync;

/// The url the token is stored under in the credential store.
pub const CREDENTIAL_URL: &str = "https://api.linear.app";
/// The user name the token is stored under.
pub const CREDENTIAL_USER: &str = "bongos";
/// The environment variable read when the credential store has no token.
pub const ENV_VAR: &str = "LINEAR_API_KEY";
/// The toast of a command that needs a token when there is none.
pub const NO_TOKEN_MESSAGE: &str = "No Linear token: run linear: set token, or set LINEAR_API_KEY";

/// What makes a [`Token`] a Linear key: its marker, its `Debug` text and the shape of other keys.
#[derive(Clone, Copy, Debug)]
pub struct LinearKey;

impl SecretKind for LinearKey {
    const MARKER: &'static str = "[redacted]";
    const DEBUG: &'static str = "Token(<redacted>)";
    const PATTERNS: &'static [&'static str] = &[];
    // After the control characters became spaces, a key broken by one is whole again.
    const PATTERNS_AFTER_CONTROL: &'static [&'static str] =
        &[r"(?:lin_api_|lin_oauth_)[A-Za-z0-9_-]*"];
}

/// A Linear API key. It has no `Display`, and `Debug` redacts it.
pub type Token = Secret<LinearKey>;

/// Where the Linear token lives and what the modal says.
pub struct LinearSpec;

impl SlotSpec for LinearSpec {
    type Kind = LinearKey;
    type Client = dyn LinearApi;

    const NAME: &'static str = "Linear";
    const CREDENTIAL_URL: &'static str = CREDENTIAL_URL;
    const CREDENTIAL_USER: &'static str = CREDENTIAL_USER;
    const ENV_VAR: Option<&'static str> = Some(ENV_VAR);
    const READ_ERRORS: ReadErrorMode = ReadErrorMode::WarnAndFallBack;
    const NOT_TEXT: &'static str = "the stored Linear token is not text";
}

impl ModalSpec for LinearSpec {
    const TITLE: &'static str = "Linear API key";
    const PLACEHOLDER: &'static str = "";
    const HINT: &'static str = "Checked with Linear, then stored in the credential store";
    const KEY_CONTEXT: &'static str = "LinearTokenPrompt";
    const NOT_SAVED_PREFIX: &'static str = "Linear token not saved";
    const COULD_NOT_SAVE_PREFIX: &'static str = "Could not save the Linear token";
    const NOT_AVAILABLE: &'static str =
        "The Linear client is not available, so the token was not checked or saved";

    fn saved(detail: &str) -> String {
        format!("Linear token saved ({detail})")
    }
}

type Slot = CredentialSlot<LinearSpec>;

/// The masked one-line modal.
pub(crate) type TokenModal = bongos_integration_ui::TokenModal<LinearSpec>;

/// Builds the client that sends requests with a token. The HTTP client installs it; tests install
/// one that returns a fake.
pub type ClientFactory = Arc<dyn Fn(&Token) -> Arc<dyn LinearApi> + Send + Sync>;

/// Replaces the credential store the token is read from and written to. Without a call the
/// application's store is used.
pub fn install_credentials_provider(provider: Arc<dyn CredentialsProvider>, cx: &mut App) {
    Slot::install_credentials_provider(provider, cx);
}

/// Installs the builder of the client that checks a new token.
pub fn install_client_factory(factory: ClientFactory, cx: &mut App) {
    Slot::install_client_factory(factory, cx);
}

/// Replaces the environment lookup, for tests.
pub fn install_env(reader: impl Fn(&str) -> Option<String> + Send + Sync + 'static, cx: &mut App) {
    Slot::install_env(reader, cx);
}

/// The token: the credential store first, then `LINEAR_API_KEY`. `None` when neither has one.
pub async fn read_token(
    provider: &dyn CredentialsProvider,
    env: &(dyn Fn(&str) -> Option<String> + Send + Sync),
    cx: &AsyncApp,
) -> Option<Token> {
    Slot::read_token(provider, env, cx).await.ok().flatten()
}

/// Hands the current token, or `None`, to `then`, and tells the sync whether one exists and the
/// client that uses it. The one place the token is read for a command.
fn read_current(
    cx: &mut Context<Workspace>,
    then: impl FnOnce(&mut Workspace, Option<Token>, &mut Context<Workspace>) + 'static,
) {
    let provider = Slot::credentials(cx);
    let env = Slot::env(cx);
    cx.spawn(async move |workspace, cx| {
        let token = read_token(&*provider, &*env, cx).await;
        workspace
            .update(cx, |workspace, cx| {
                connect(token.as_ref(), cx);
                then(workspace, token, cx)
            })
            .ok();
    })
    .detach();
}

/// Tells the sync about `token`: that one exists, and the client built with it.
fn connect(token: Option<&Token>, cx: &mut App) {
    let client = token.and_then(|token| Slot::client_factory(cx).map(|factory| factory(token)));
    if let Some(sync) = sync::global(cx) {
        sync.update(cx, |sync, cx| {
            sync.set_token(token.is_some(), client);
            sync.publish_status(cx);
            cx.notify();
        });
    }
}

/// Reads the token without a workspace and tells the sync about it, for a refresh that starts
/// before any command ran. Returns whether a token exists. Nothing is sent.
pub(crate) async fn load(cx: &mut gpui::AsyncApp) -> bool {
    let (provider, env) = cx.update(|cx| (Slot::credentials(cx), Slot::env(cx)));
    let token = read_token(&*provider, &*env, cx).await;
    cx.update(|cx| connect(token.as_ref(), cx));
    token.is_some()
}

/// Reads the token and hands it to `then`, or toasts [`NO_TOKEN_MESSAGE`] and does nothing else.
/// Every Linear command that sends a request goes through this.
pub fn with_token(
    cx: &mut Context<Workspace>,
    then: impl FnOnce(&mut Workspace, Token, &mut Context<Workspace>) + 'static,
) {
    read_current(cx, |workspace, token, cx| match token {
        Some(token) => then(workspace, token, cx),
        None => show_toast(workspace, NO_TOKEN_MESSAGE.to_string(), cx),
    });
}

/// Hands `then` whether a token exists, and nothing else about it.
pub(crate) fn with_token_state(
    cx: &mut Context<Workspace>,
    then: impl FnOnce(&mut Workspace, bool, &mut Context<Workspace>) + 'static,
) {
    read_current(cx, |workspace, token, cx| {
        then(workspace, token.is_some(), cx)
    });
}

/// Checks `token` with one `viewer()` request, through the sync's gate, and stores it when Linear
/// accepts it, then toasts the outcome. A rejected token stores nothing.
fn submit_token(workspace: WeakEntity<Workspace>, token: Token, cx: &mut App) {
    let provider = Slot::credentials(cx);
    let toast = |message: String, cx: &mut App| {
        workspace
            .update(cx, |workspace, cx| show_toast(workspace, message, cx))
            .ok();
    };
    let (Some(factory), Some(sync)) = (Slot::client_factory(cx), sync::global(cx)) else {
        toast(LinearSpec::NOT_AVAILABLE.to_string(), cx);
        return;
    };
    let client = factory(&token);
    let started = sync.update(cx, |sync, cx| sync.verify_token(&*client, cx));
    let check = match started {
        Ok(check) => check,
        Err(refusal) => {
            toast(refusal.to_string(), cx);
            return;
        }
    };
    cx.spawn(async move |cx| {
        let outcome = check_and_store::<LinearSpec>(
            &token,
            async move { check.await.map_err(|error| error.to_string()) },
            &*provider,
            cx,
        )
        .await;
        if outcome.saved {
            sync.update(cx, |sync, cx| {
                sync.accept_token(client);
                sync.publish_status(cx);
                cx.notify();
            });
        }
        workspace
            .update(cx, |workspace, cx| {
                show_toast(workspace, outcome.message, cx)
            })
            .ok();
    })
    .detach();
}

/// Opens the masked token modal.
pub(crate) fn set_token(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let weak = cx.entity().downgrade();
    let submit: bongos_integration_ui::Submit<LinearSpec> =
        Rc::new(move |token, _, cx| submit_token(weak.clone(), token, cx));
    workspace.toggle_modal(window, cx, |window, cx| TokenModal::new(submit, window, cx));
}

/// Deletes the stored token. A token in `LINEAR_API_KEY` stays, as bongos does not touch it.
pub(crate) fn clear_token(_: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>) {
    let provider = Slot::credentials(cx);
    cx.spawn(async move |workspace, cx| {
        let deleted = Slot::clear(&*provider, cx).await;
        workspace
            .update(cx, |workspace, cx| {
                let message = match deleted {
                    Ok(()) => {
                        log::info!("removed the Linear token");
                        // The next command reads the environment again and connects if it has one.
                        if let Some(sync) = sync::global(cx) {
                            sync.update(cx, |sync, cx| {
                                sync.set_token(false, None);
                                sync.publish_status(cx);
                                cx.notify();
                            });
                        }
                        "Linear token removed".to_string()
                    }
                    Err(error) => format!("Could not remove the Linear token: {error}"),
                };
                show_toast(workspace, message, cx)
            })
            .ok();
    })
    .detach();
}
