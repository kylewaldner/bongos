//! The Notion token: a masked one-line modal, the check against Notion, and the credential store.
//!
//! `notion: set token` opens [`SetTokenModal`], checks what was typed with exactly one `me()`
//! request and, only if Notion accepts it, stores it in the credential store under
//! [`CREDENTIAL_URL`]. `notion: clear token` deletes it. [`read_token`] reads the store first and
//! then the `NOTION_TOKEN` environment variable.
//!
//! The token never reaches a file bongos writes, a log line, a toast, the clipboard, the primary
//! selection or the kill ring: [`Token`] has no `Display` and a redacted `Debug`, every message
//! built from an error passes through the token's redactor, the `Authorization` header is marked
//! sensitive where it is built ([`authorization`]), and the modal blocks copy, cut and kill
//! while it is masked. The only place the bytes are kept at rest is the credential store. Every
//! command reads the token through [`with_token`]; the sync learns from there whether one exists.

use std::rc::Rc;
use std::sync::Arc;

use bongos_integration_core::{Secret, SecretKind};
use bongos_integration_gpui::{CredentialSlot, ReadErrorMode, SlotSpec};
use bongos_integration_ui::{ModalSpec, Submit, check_and_store};
use bongos_notion_model::NotionApi;
use credentials_provider::CredentialsProvider;
use gpui::{App, AsyncApp, Context, WeakEntity, Window};
use http_client::http::HeaderValue;
use workspace::Workspace;

use crate::actions::show_toast;
use crate::sync::NotionSync;

/// The url the token is stored under in the credential store.
pub const CREDENTIAL_URL: &str = "https://api.notion.com";
/// The user name the token is stored under.
pub const CREDENTIAL_USER: &str = "bongos";
/// The environment variable read when the credential store has no token.
pub const ENV_VAR: &str = "NOTION_TOKEN";
/// The message of a command that needs a token when there is none.
pub const NO_TOKEN_MESSAGE: &str = "No Notion token: run notion: set token, or set NOTION_TOKEN.";
/// The toast of `notion: set token` while no client can check a token.
pub const UNAVAILABLE_MESSAGE: &str =
    "Notion is not available, so the token was not checked or saved";

/// What makes a [`Token`] a Notion key: its marker and its `Debug` text.
#[derive(Clone, Copy, Debug)]
pub struct NotionKey;

impl SecretKind for NotionKey {
    const MARKER: &'static str = "[redacted]";
    const DEBUG: &'static str = "Token(<redacted>)";
    const PATTERNS: &'static [&'static str] = &[];
    const PATTERNS_AFTER_CONTROL: &'static [&'static str] = &[];
}

/// A Notion integration token. It has no `Display`, and `Debug` redacts it.
pub type Token = Secret<NotionKey>;

/// The `Authorization` header value (`Bearer <token>`), marked sensitive so it is never printed
/// by the HTTP stack. `None` when the token cannot be a header value.
pub fn authorization(token: &Token) -> Option<HeaderValue> {
    let mut value = HeaderValue::from_str(&format!("Bearer {}", token.expose())).ok()?;
    value.set_sensitive(true);
    Some(value)
}

/// Where the Notion token lives and what the modal says.
pub struct NotionSpec;

impl SlotSpec for NotionSpec {
    type Kind = NotionKey;
    type Client = dyn NotionApi;

    const NAME: &'static str = "Notion";
    const CREDENTIAL_URL: &'static str = CREDENTIAL_URL;
    const CREDENTIAL_USER: &'static str = CREDENTIAL_USER;
    const ENV_VAR: Option<&'static str> = Some(ENV_VAR);
    const READ_ERRORS: ReadErrorMode = ReadErrorMode::WarnAndFallBack;
    const NOT_TEXT: &'static str = "the stored Notion token is not text";
}

impl ModalSpec for NotionSpec {
    const TITLE: &'static str = "Notion token";
    const PLACEHOLDER: &'static str = "";
    const HINT: &'static str = "Checked with Notion, then stored in the credential store";
    const KEY_CONTEXT: &'static str = "NotionTokenPrompt";
    const NOT_SAVED_PREFIX: &'static str = "Notion token not saved";
    const COULD_NOT_SAVE_PREFIX: &'static str =
        "Could not save the Notion token to the keychain; set NOTION_TOKEN instead";
    const NOT_AVAILABLE: &'static str = UNAVAILABLE_MESSAGE;

    fn saved(detail: &str) -> String {
        format!("Notion token saved ({detail})")
    }
}

type Slot = CredentialSlot<NotionSpec>;

/// The masked one-line modal.
pub type SetTokenModal = bongos_integration_ui::TokenModal<NotionSpec>;

/// Builds the client that sends requests with a token. The HTTP client installs it; tests install
/// one that returns a fake.
pub type ClientFactory = Arc<dyn Fn(&Token) -> Arc<dyn NotionApi> + Send + Sync>;

/// Installs the builder of the client that checks a new token.
pub fn install_client_factory(factory: ClientFactory, cx: &mut App) {
    Slot::install_client_factory(factory, cx);
}

/// Replaces the credential store the token is read from and written to. Without a call the
/// application's store is used.
#[cfg(any(test, feature = "test-support"))]
pub fn install_credentials_provider(provider: Arc<dyn CredentialsProvider>, cx: &mut App) {
    Slot::install_credentials_provider(provider, cx);
}

/// Replaces the environment lookup, for tests.
#[cfg(any(test, feature = "test-support"))]
pub fn install_env(reader: impl Fn(&str) -> Option<String> + Send + Sync + 'static, cx: &mut App) {
    Slot::install_env(reader, cx);
}

/// The token: the credential store first, then `NOTION_TOKEN`. `None` when neither has one.
pub async fn read_token(
    provider: &dyn CredentialsProvider,
    env: &(dyn Fn(&str) -> Option<String> + Send + Sync),
    cx: &AsyncApp,
) -> Option<Token> {
    Slot::read_token(provider, env, cx).await.ok().flatten()
}

/// Whether the sync knows of a token, for the settings page. Never the token itself.
pub fn token_is_set(cx: &App) -> bool {
    NotionSync::try_global(cx).is_some_and(|sync| sync.read(cx).has_token())
}

fn set_has_token(has_token: bool, cx: &mut App) {
    if let Some(sync) = NotionSync::try_global(cx) {
        sync.update(cx, |sync, cx| {
            sync.set_has_token(has_token);
            cx.notify();
        });
        let status = sync.read(cx).status();
        crate::sync::publish_status_value(status, cx);
    }
}

/// Reads the token as every command does and tells the sync whether one exists. Never the
/// network: the credential store, then `NOTION_TOKEN`.
pub(crate) async fn read_command_token(cx: &AsyncApp) -> Option<Token> {
    let (provider, env) = cx.update(|cx| (Slot::credentials(cx), Slot::env(cx)));
    let token = read_token(&*provider, &*env, cx).await;
    cx.update(|cx| set_has_token(token.is_some(), cx));
    token
}

/// The API a command talks to with `token`: a client from the installed factory, else the one
/// the sync was created with (tests create it around a fake).
pub(crate) fn client_for(token: &Token, cx: &App) -> Option<Arc<dyn NotionApi>> {
    match Slot::client_factory(cx) {
        Some(factory) => Some(factory(token)),
        None => NotionSync::try_global(cx).map(|sync| sync.read(cx).api()),
    }
}

/// Learns once whether a token exists, so the add link prompt knows whether to fetch a title.
/// Does nothing while the sync is off or before a client factory exists.
pub(crate) fn prime_token(cx: &mut App) {
    if !crate::settings::notion_enabled(cx) || Slot::client_factory(cx).is_none() {
        return;
    }
    cx.spawn(async move |cx| {
        read_command_token(cx).await;
    })
    .detach();
}

/// Reads the token and hands it to `then`, or toasts [`NO_TOKEN_MESSAGE`] and sends nothing.
/// Every Notion command that sends a request goes through this; it also tells the sync whether a
/// token exists.
pub fn with_token(
    cx: &mut Context<Workspace>,
    then: impl FnOnce(&mut Workspace, Token, &mut Context<Workspace>) + 'static,
) {
    let provider = Slot::credentials(cx);
    let env = Slot::env(cx);
    cx.spawn(async move |workspace, cx| {
        let token = read_token(&*provider, &*env, cx).await;
        workspace
            .update(cx, |workspace, cx| {
                set_has_token(token.is_some(), cx);
                match token {
                    Some(token) => then(workspace, token, cx),
                    None => show_toast(workspace, NO_TOKEN_MESSAGE.to_string(), cx),
                }
            })
            .ok();
    })
    .detach();
}

/// Checks `token` with one `me()` request and stores it when Notion accepts it, then toasts the
/// outcome. A rejected token, a failed request or a failed write stores nothing.
fn submit_token(workspace: WeakEntity<Workspace>, token: Token, cx: &mut App) {
    let provider = Slot::credentials(cx);
    let Some(factory) = Slot::client_factory(cx) else {
        workspace
            .update(cx, |workspace, cx| {
                show_toast(workspace, NotionSpec::NOT_AVAILABLE.to_string(), cx)
            })
            .ok();
        return;
    };
    let check = factory(&token).me();
    cx.spawn(async move |cx| {
        let outcome = check_and_store::<NotionSpec>(
            &token,
            async move { check.await.map_err(|error| error.to_string()) },
            &*provider,
            cx,
        )
        .await;
        if outcome.saved {
            cx.update(|cx| set_has_token(true, cx));
        }
        workspace
            .update(cx, |workspace, cx| {
                show_toast(workspace, outcome.message, cx)
            })
            .ok();
    })
    .detach();
}

/// Opens the masked token modal. A second opening replaces the first.
pub(crate) fn set_token(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if workspace.active_modal::<SetTokenModal>(cx).is_some() {
        workspace.hide_modal(window, cx);
    }
    let weak = cx.entity().downgrade();
    let submit: Submit<NotionSpec> =
        Rc::new(move |token, _, cx| submit_token(weak.clone(), token, cx));
    workspace.toggle_modal(window, cx, |window, cx| {
        SetTokenModal::new(submit, window, cx)
    });
}

/// Deletes the stored token. A token in `NOTION_TOKEN` stays, as bongos does not touch it.
pub(crate) fn clear_token(_: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>) {
    let provider = Slot::credentials(cx);
    cx.spawn(async move |workspace, cx| {
        let deleted = Slot::clear(&*provider, cx).await;
        workspace
            .update(cx, |workspace, cx| {
                let message = match deleted {
                    Ok(()) => {
                        log::info!("removed the Notion token");
                        // The next command reads the environment again.
                        set_has_token(false, cx);
                        "Notion token removed".to_string()
                    }
                    Err(error) => format!("Could not remove the Notion token: {error}"),
                };
                show_toast(workspace, message, cx)
            })
            .ok();
    })
    .detach();
}
