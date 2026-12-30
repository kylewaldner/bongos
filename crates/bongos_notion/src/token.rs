//! The Notion token: a masked one-line modal, the check against Notion, and the credential store.
//!
//! `notion: set token` opens [`SetTokenModal`], checks what was typed with exactly one `me()`
//! request and, only if Notion accepts it, stores it in the credential store under
//! [`CREDENTIAL_URL`]. `notion: clear token` deletes it. [`read_token`] reads the store first and
//! then the `NOTION_TOKEN` environment variable.
//!
//! The token never reaches a file bongos writes, a log line, a toast, the clipboard, the primary
//! selection or the kill ring: [`Token`] has no `Display` and a redacted `Debug`, every message
//! built from an error passes through [`Token::redact`], the `Authorization` header is marked
//! sensitive where it is built ([`Token::authorization`]), and the modal blocks copy, cut and kill
//! while it is masked. The only place the bytes are kept at rest is the credential store. Every
//! command reads the token through [`with_token`]; the sync learns from there whether one exists.

use std::fmt;
use std::sync::Arc;

use bongos_notion_model::NotionApi;
use credentials_provider::CredentialsProvider;
use editor::Editor;
use editor::actions::{Copy, CopyAndTrim, Cut, CutToEndOfLine, KillRingCut};
use gpui::{
    App, AppContext as _, AsyncApp, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, Global, IntoElement, Render, Styled, WeakEntity, Window,
};
use http_client::http::HeaderValue;
use ui::{
    ActiveTheme as _, DynamicSpacing, Headline, HeadlineSize, Icon, IconName, IconSize,
    InteractiveElement as _, Label, LabelCommon as _, LabelSize, ParentElement as _,
    StyledExt as _, StyledTypography as _, div, h_flex, v_flex,
};
use workspace::{ModalView, Workspace};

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

/// A Notion integration token. It has no `Display`, and `Debug` redacts it.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(Arc<str>);

impl Token {
    /// The token in `text` without surrounding white space, or `None` when nothing is left.
    pub fn new(text: &str) -> Option<Self> {
        let text = text.trim();
        (!text.is_empty()).then(|| Self(Arc::from(text)))
    }

    /// The token itself, for the one place that sends or stores it.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// The `Authorization` header value (`Bearer <token>`), marked sensitive so it is never
    /// printed by the HTTP stack. `None` when the token cannot be a header value.
    pub fn authorization(&self) -> Option<HeaderValue> {
        HeaderValue::from_str(&format!("Bearer {}", self.expose()))
            .ok()
            .map(|mut value| {
                value.set_sensitive(true);
                value
            })
    }

    /// `text` with every occurrence of the token replaced, for messages built from errors that
    /// might quote what was sent.
    pub fn redact(&self, text: &str) -> String {
        text.replace(&*self.0, "[redacted]")
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(<redacted>)")
    }
}

/// Builds the client that sends requests with a token. The HTTP client installs it; tests install
/// one that returns a fake.
pub type ClientFactory = Arc<dyn Fn(&Token) -> Arc<dyn NotionApi> + Send + Sync>;

/// Reads an environment variable; tests replace it.
type EnvReader = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

struct InstalledClientFactory(ClientFactory);

impl Global for InstalledClientFactory {}

/// Installs the builder of the client that checks a new token.
pub fn install_client_factory(factory: ClientFactory, cx: &mut App) {
    cx.set_global(InstalledClientFactory(factory));
}

fn installed_factory(cx: &App) -> Option<ClientFactory> {
    cx.try_global::<InstalledClientFactory>()
        .map(|installed| installed.0.clone())
}

#[cfg(any(test, feature = "test-support"))]
struct InstalledCredentials(Arc<dyn CredentialsProvider>);
#[cfg(any(test, feature = "test-support"))]
struct InstalledEnv(EnvReader);

#[cfg(any(test, feature = "test-support"))]
impl Global for InstalledCredentials {}
#[cfg(any(test, feature = "test-support"))]
impl Global for InstalledEnv {}

/// Replaces the credential store the token is read from and written to, for tests. Without a
/// call the application's store is used.
#[cfg(any(test, feature = "test-support"))]
pub fn install_credentials_provider(provider: Arc<dyn CredentialsProvider>, cx: &mut App) {
    cx.set_global(InstalledCredentials(provider));
}

/// Replaces the environment lookup, for tests.
#[cfg(any(test, feature = "test-support"))]
pub fn install_env(reader: impl Fn(&str) -> Option<String> + Send + Sync + 'static, cx: &mut App) {
    cx.set_global(InstalledEnv(Arc::new(reader)));
}

fn credentials(cx: &App) -> Arc<dyn CredentialsProvider> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(installed) = cx.try_global::<InstalledCredentials>() {
        return installed.0.clone();
    }
    zed_credentials_provider::global(cx)
}

fn env_reader(_cx: &App) -> EnvReader {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(installed) = _cx.try_global::<InstalledEnv>() {
        return installed.0.clone();
    }
    Arc::new(|name| std::env::var(name).ok())
}

/// The token: the credential store first, then `NOTION_TOKEN`. `None` when neither has one.
pub async fn read_token(
    provider: &dyn CredentialsProvider,
    env: &(dyn Fn(&str) -> Option<String> + Send + Sync),
    cx: &AsyncApp,
) -> Option<Token> {
    match provider.read_credentials(CREDENTIAL_URL, cx).await {
        Ok(Some((_, bytes))) => {
            if let Some(token) = String::from_utf8(bytes).ok().and_then(|t| Token::new(&t)) {
                return Some(token);
            }
        }
        Ok(None) => {}
        Err(_) => log::warn!("could not read the Notion token from the credential store"),
    }
    env(ENV_VAR).and_then(|value| Token::new(&value))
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
    }
}

/// Reads the token as every command does and tells the sync whether one exists. Never the
/// network: the credential store, then `NOTION_TOKEN`.
pub(crate) async fn read_command_token(cx: &AsyncApp) -> Option<Token> {
    let (provider, env) = cx.update(|cx| (credentials(cx), env_reader(cx)));
    let token = read_token(&*provider, &*env, cx).await;
    cx.update(|cx| set_has_token(token.is_some(), cx));
    token
}

/// The API a command talks to with `token`: a client from the installed factory, else the one
/// the sync was created with (tests create it around a fake).
pub(crate) fn client_for(token: &Token, cx: &App) -> Option<Arc<dyn NotionApi>> {
    match installed_factory(cx) {
        Some(factory) => Some(factory(token)),
        None => NotionSync::try_global(cx).map(|sync| sync.read(cx).api()),
    }
}

/// Learns once whether a token exists, so the add link prompt knows whether to fetch a title.
/// Does nothing while the sync is off or before a client factory exists.
pub(crate) fn prime_token(cx: &mut App) {
    if !crate::settings::notion_enabled(cx) || installed_factory(cx).is_none() {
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
    let provider = credentials(cx);
    let env = env_reader(cx);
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
fn check_and_store(workspace: WeakEntity<Workspace>, token: Token, cx: &mut App) {
    let provider = credentials(cx);
    let Some(factory) = installed_factory(cx) else {
        workspace
            .update(cx, |workspace, cx| {
                show_toast(workspace, UNAVAILABLE_MESSAGE.to_string(), cx)
            })
            .ok();
        return;
    };
    let check = factory(&token).me();
    cx.spawn(async move |cx| {
        let message = match check.await {
            Ok(name) => {
                let stored = provider
                    .write_credentials(
                        CREDENTIAL_URL,
                        CREDENTIAL_USER,
                        token.expose().as_bytes(),
                        cx,
                    )
                    .await;
                match stored {
                    Ok(()) => {
                        log::info!("stored the Notion token");
                        cx.update(|cx| set_has_token(true, cx));
                        token.redact(&format!("Notion token saved ({name})"))
                    }
                    Err(error) => token.redact(&format!(
                        "Could not save the Notion token to the keychain ({error}); set NOTION_TOKEN instead"
                    )),
                }
            }
            Err(error) => token.redact(&format!("Notion token not saved: {error}")),
        };
        workspace
            .update(cx, |workspace, cx| show_toast(workspace, message, cx))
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
    workspace.toggle_modal(window, cx, |window, cx| {
        SetTokenModal::new(weak, window, cx)
    });
}

/// Deletes the stored token. A token in `NOTION_TOKEN` stays, as bongos does not touch it.
pub(crate) fn clear_token(_: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>) {
    let provider = credentials(cx);
    cx.spawn(async move |workspace, cx| {
        let deleted = provider.delete_credentials(CREDENTIAL_URL, cx).await;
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

/// The masked one-line modal. Its own view: no history, and not a picker.
pub struct SetTokenModal {
    editor: Entity<Editor>,
    workspace: WeakEntity<Workspace>,
}

impl SetTokenModal {
    fn new(workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_masked(true, cx);
            editor
        });
        Self { editor, workspace }
    }

    #[cfg(test)]
    pub(crate) fn editor(&self) -> &Entity<Editor> {
        &self.editor
    }

    fn cancel(&mut self, _: &menu::Cancel, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.clear(window, cx));
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.editor.update(cx, |editor, cx| {
            let text = editor.text(cx);
            editor.clear(window, cx);
            text
        });
        cx.emit(DismissEvent);
        if let Some(token) = Token::new(&text) {
            check_and_store(self.workspace.clone(), token, cx);
        }
    }
}

impl EventEmitter<DismissEvent> for SetTokenModal {}
impl ModalView for SetTokenModal {}

impl Focusable for SetTokenModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for SetTokenModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("NotionTokenPrompt")
            // The editor masks what it shows, not what it copies: while the token is typed, the
            // copy, cut and Emacs kill commands do nothing, so neither the clipboard nor the kill
            // ring can receive it. Capture runs before the editor's own handlers.
            .capture_action(|_: &Copy, _, cx| cx.stop_propagation())
            .capture_action(|_: &CopyAndTrim, _, cx| cx.stop_propagation())
            .capture_action(|_: &Cut, _, cx| cx.stop_propagation())
            .capture_action(|_: &CutToEndOfLine, _, cx| cx.stop_propagation())
            .capture_action(|_: &KillRingCut, _, cx| cx.stop_propagation())
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .elevation_2(cx)
            .size_full()
            .child(
                h_flex()
                    .font_buffer(cx)
                    .px(DynamicSpacing::Base12.rems(cx))
                    .pt(DynamicSpacing::Base08.rems(cx))
                    .pb(DynamicSpacing::Base04.rems(cx))
                    .w_full()
                    .gap_1p5()
                    .child(Icon::new(IconName::LockOutlined).size(IconSize::XSmall))
                    .child(Headline::new("Notion token").size(HeadlineSize::XSmall)),
            )
            .child(
                div()
                    .font_buffer(cx)
                    .text_buffer(cx)
                    .py_2()
                    .px_3()
                    .bg(cx.theme().colors().editor_background)
                    .border_t_1()
                    .border_color(cx.theme().colors().border_variant)
                    .size_full()
                    .overflow_hidden()
                    .child(self.editor.clone())
                    .child(
                        Label::new("Checked with Notion, then stored in the credential store")
                            .size(LabelSize::Small),
                    ),
            )
    }
}
