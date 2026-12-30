//! One integration's place in the credential store: where its token is stored, the environment
//! variable read when the store has none, and the globals tests replace (the store, the
//! environment lookup and the builder of the client that sends requests with the token).
//!
//! [`CredentialSlot`] is generic over a [`SlotSpec`], so two integrations never share a global.
//! Nothing is cached: every read goes to the store.

use std::marker::PhantomData;
use std::sync::Arc;

use bongos_integration_core::{Secret, SecretKind};
use credentials_provider::CredentialsProvider;
use gpui::{App, AsyncApp, Global};

/// What a store read does when it cannot give a token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadErrorMode {
    /// A store error is logged and the environment variable is read; a stored value that is not
    /// usable text (or text that does not parse) falls back to the environment variable silently.
    WarnAndFallBack,
    /// A store error, or a stored value that is not text, is returned as an error. A stored text
    /// that does not parse reads as missing. The environment variable is never read.
    Fail,
}

/// Where one integration keeps its token.
pub trait SlotSpec: 'static {
    /// The kind of the token.
    type Kind: SecretKind;
    /// The client built with the token.
    type Client: ?Sized + Send + Sync + 'static;

    /// The integration's name in messages ("Linear").
    const NAME: &'static str;
    /// The url the token is stored under in the credential store.
    const CREDENTIAL_URL: &'static str;
    /// The user name the token is stored under.
    const CREDENTIAL_USER: &'static str;
    /// The environment variable read when the store has no token, if any. Only
    /// [`ReadErrorMode::WarnAndFallBack`] reads it; [`ReadErrorMode::Fail`] never does, so it
    /// should be `None` with `Fail`.
    const ENV_VAR: Option<&'static str>;
    /// What a store read does when it cannot give a token.
    const READ_ERRORS: ReadErrorMode;
    /// The error of a [`ReadErrorMode::Fail`] read whose stored value is not text.
    const NOT_TEXT: &'static str;

    /// Parses stored or environment text into a token; `None` when it is not one. A stored text
    /// that does not parse reads as missing. The default is [`Secret::new`].
    fn parse(text: &str) -> Option<Secret<Self::Kind>> {
        Secret::new(text)
    }

    /// The error of a [`ReadErrorMode::Fail`] read the store failed, made from the store's error
    /// text. It must not show a token. The default drops the store's text.
    fn read_error(_store_error: &str) -> String {
        format!(
            "could not read the {} token from the credential store",
            Self::NAME
        )
    }
}

/// Builds the client that sends requests with a token.
pub type ClientFactory<P> =
    Arc<dyn Fn(&Secret<<P as SlotSpec>::Kind>) -> Arc<<P as SlotSpec>::Client> + Send + Sync>;

/// Reads an environment variable; tests replace it.
pub type EnvReader = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

struct InstalledCredentials<P>(Arc<dyn CredentialsProvider>, PhantomData<fn() -> P>);
struct InstalledEnv<P>(EnvReader, PhantomData<fn() -> P>);
struct InstalledClientFactory<P: SlotSpec>(ClientFactory<P>);

impl<P: 'static> Global for InstalledCredentials<P> {}
impl<P: 'static> Global for InstalledEnv<P> {}
impl<P: SlotSpec> Global for InstalledClientFactory<P> {}

/// The credential store, environment and client factory of the integration `P`.
pub struct CredentialSlot<P: SlotSpec>(PhantomData<fn() -> P>);

impl<P: SlotSpec> CredentialSlot<P> {
    /// Replaces the credential store the token is read from and written to. Without a call the
    /// application's store is used.
    pub fn install_credentials_provider(provider: Arc<dyn CredentialsProvider>, cx: &mut App) {
        cx.set_global(InstalledCredentials::<P>(provider, PhantomData));
    }

    /// Replaces the environment lookup, for tests. Does nothing when `P` reads no variable
    /// (`ENV_VAR` is `None`), which includes every [`ReadErrorMode::Fail`] spec: `Fail` never
    /// reads the variable.
    pub fn install_env(
        reader: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
        cx: &mut App,
    ) {
        if P::ENV_VAR.is_some() {
            cx.set_global(InstalledEnv::<P>(Arc::new(reader), PhantomData));
        }
    }

    /// Installs the builder of the client that sends requests with the token.
    pub fn install_client_factory(factory: ClientFactory<P>, cx: &mut App) {
        cx.set_global(InstalledClientFactory::<P>(factory));
    }

    /// The installed client factory, or `None` before [`Self::install_client_factory`].
    pub fn client_factory(cx: &App) -> Option<ClientFactory<P>> {
        cx.try_global::<InstalledClientFactory<P>>()
            .map(|installed| installed.0.clone())
    }

    /// The installed credential store, or the application's.
    pub fn credentials(cx: &App) -> Arc<dyn CredentialsProvider> {
        match cx.try_global::<InstalledCredentials<P>>() {
            Some(installed) => installed.0.clone(),
            None => zed_credentials_provider::global(cx),
        }
    }

    /// The installed environment lookup, or the process environment.
    pub fn env(cx: &App) -> EnvReader {
        match cx.try_global::<InstalledEnv<P>>() {
            Some(installed) => installed.0.clone(),
            None => Arc::new(|name| std::env::var(name).ok()),
        }
    }

    /// The token: the credential store first, then (in [`ReadErrorMode::WarnAndFallBack`]) the
    /// environment variable. `Ok(None)` when neither has one. An error never shows a token.
    pub async fn read_token(
        provider: &dyn CredentialsProvider,
        env: &(dyn Fn(&str) -> Option<String> + Send + Sync),
        cx: &AsyncApp,
    ) -> Result<Option<Secret<P::Kind>>, String> {
        let stored = provider.read_credentials(P::CREDENTIAL_URL, cx).await;
        match P::READ_ERRORS {
            ReadErrorMode::WarnAndFallBack => {
                match stored {
                    Ok(Some((_, bytes))) => {
                        if let Some(secret) = String::from_utf8(bytes)
                            .ok()
                            .and_then(|text| P::parse(&text))
                        {
                            return Ok(Some(secret));
                        }
                    }
                    Ok(None) => {}
                    Err(_) => log::warn!(
                        "could not read the {} token from the credential store",
                        P::NAME
                    ),
                }
                Ok(P::ENV_VAR
                    .and_then(|name| env(name))
                    .and_then(|text| P::parse(&text)))
            }
            ReadErrorMode::Fail => {
                let stored = stored.map_err(|error| P::read_error(&format!("{error:#}")))?;
                let Some((_, bytes)) = stored else {
                    return Ok(None);
                };
                let Ok(text) = String::from_utf8(bytes) else {
                    return Err(P::NOT_TEXT.to_string());
                };
                Ok(P::parse(&text))
            }
        }
    }

    /// Writes `secret` to the store under [`SlotSpec::CREDENTIAL_URL`] and
    /// [`SlotSpec::CREDENTIAL_USER`].
    pub async fn store(
        provider: &dyn CredentialsProvider,
        secret: &Secret<P::Kind>,
        cx: &AsyncApp,
    ) -> anyhow::Result<()> {
        provider
            .write_credentials(
                P::CREDENTIAL_URL,
                P::CREDENTIAL_USER,
                secret.expose().as_bytes(),
                cx,
            )
            .await
    }

    /// Deletes the stored token. An environment variable stays.
    pub async fn clear(provider: &dyn CredentialsProvider, cx: &AsyncApp) -> anyhow::Result<()> {
        provider.delete_credentials(P::CREDENTIAL_URL, cx).await
    }
}
