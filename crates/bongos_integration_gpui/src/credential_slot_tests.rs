use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use bongos_integration_core::{Secret, SecretKind};
use credentials_provider::CredentialsProvider;
use gpui::{AsyncApp, TestAppContext};

use crate::{CredentialSlot, ReadErrorMode, SlotSpec};

struct AlphaKind;

impl SecretKind for AlphaKind {
    const MARKER: &'static str = "[alpha]";
    const DEBUG: &'static str = "AlphaToken(<redacted>)";
    const PATTERNS: &'static [&'static str] = &[];
    const PATTERNS_AFTER_CONTROL: &'static [&'static str] = &[];
}

struct BetaKind;

impl SecretKind for BetaKind {
    const MARKER: &'static str = "[beta]";
    const DEBUG: &'static str = "BetaToken(<redacted>)";
    const PATTERNS: &'static [&'static str] = &[];
    const PATTERNS_AFTER_CONTROL: &'static [&'static str] = &[];
}

/// A store that warns and falls back to `ALPHA_TOKEN`, like Linear and Notion.
struct Alpha;

impl SlotSpec for Alpha {
    type Kind = AlphaKind;
    type Client = str;
    const NAME: &'static str = "Alpha";
    const CREDENTIAL_URL: &'static str = "https://alpha.example";
    const CREDENTIAL_USER: &'static str = "alpha-user";
    const ENV_VAR: Option<&'static str> = Some("ALPHA_TOKEN");
    const READ_ERRORS: ReadErrorMode = ReadErrorMode::WarnAndFallBack;
    const NOT_TEXT: &'static str = "the stored Alpha token is not text";
}

/// A store that fails and reads no variable, like Slack.
struct Beta;

impl SlotSpec for Beta {
    type Kind = BetaKind;
    type Client = str;
    const NAME: &'static str = "Beta";
    const CREDENTIAL_URL: &'static str = "https://beta.example";
    const CREDENTIAL_USER: &'static str = "beta-user";
    const ENV_VAR: Option<&'static str> = None;
    const READ_ERRORS: ReadErrorMode = ReadErrorMode::Fail;
    const NOT_TEXT: &'static str = "the stored Beta token is not text";

    fn read_error(store_error: &str) -> String {
        store_error.replace("beta-secret", "[beta]")
    }
}

fn parse_tok(text: &str) -> Option<Secret<AlphaKind>> {
    Secret::new(text).filter(|secret| secret.expose().starts_with("tok-"))
}

/// A failing store whose parse rejects text without a `tok-` prefix.
struct Delta;

impl SlotSpec for Delta {
    type Kind = AlphaKind;
    type Client = str;
    const NAME: &'static str = "Delta";
    const CREDENTIAL_URL: &'static str = "https://delta.example";
    const CREDENTIAL_USER: &'static str = "delta-user";
    const ENV_VAR: Option<&'static str> = None;
    const READ_ERRORS: ReadErrorMode = ReadErrorMode::Fail;
    const NOT_TEXT: &'static str = "the stored Delta token is not text";

    fn parse(text: &str) -> Option<Secret<AlphaKind>> {
        parse_tok(text)
    }
}

/// A falling-back store whose parse rejects text without a `tok-` prefix.
struct Epsilon;

impl SlotSpec for Epsilon {
    type Kind = AlphaKind;
    type Client = str;
    const NAME: &'static str = "Epsilon";
    const CREDENTIAL_URL: &'static str = "https://epsilon.example";
    const CREDENTIAL_USER: &'static str = "epsilon-user";
    const ENV_VAR: Option<&'static str> = Some("ALPHA_TOKEN");
    const READ_ERRORS: ReadErrorMode = ReadErrorMode::WarnAndFallBack;
    const NOT_TEXT: &'static str = "the stored Epsilon token is not text";

    fn parse(text: &str) -> Option<Secret<AlphaKind>> {
        parse_tok(text)
    }
}

/// A falling-back store that reads no variable.
struct Zeta;

impl SlotSpec for Zeta {
    type Kind = AlphaKind;
    type Client = str;
    const NAME: &'static str = "Zeta";
    const CREDENTIAL_URL: &'static str = "https://zeta.example";
    const CREDENTIAL_USER: &'static str = "zeta-user";
    const ENV_VAR: Option<&'static str> = None;
    const READ_ERRORS: ReadErrorMode = ReadErrorMode::WarnAndFallBack;
    const NOT_TEXT: &'static str = "the stored Zeta token is not text";
}

#[derive(Clone)]
enum Stored {
    Text(&'static str),
    Bytes(Vec<u8>),
    Missing,
    Fails(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Call {
    Read(String),
    Write(String, String, Vec<u8>),
    Delete(String),
}

struct FakeProvider {
    stored: Stored,
    fail_writes: bool,
    calls: Mutex<Vec<Call>>,
}

impl FakeProvider {
    fn new(stored: Stored) -> Arc<Self> {
        Arc::new(Self {
            stored,
            fail_writes: false,
            calls: Mutex::new(Vec::new()),
        })
    }

    fn failing_writes() -> Arc<Self> {
        Arc::new(Self {
            stored: Stored::Missing,
            fail_writes: true,
            calls: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    fn record(&self, call: Call) {
        self.calls.lock().unwrap().push(call);
    }
}

impl CredentialsProvider for FakeProvider {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        _: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<(String, Vec<u8>)>>> + 'a>> {
        self.record(Call::Read(url.to_string()));
        let result = match &self.stored {
            Stored::Text(text) => Ok(Some(("user".to_string(), text.as_bytes().to_vec()))),
            Stored::Bytes(bytes) => Ok(Some(("user".to_string(), bytes.clone()))),
            Stored::Missing => Ok(None),
            Stored::Fails(message) => Err(anyhow::anyhow!(*message)),
        };
        Box::pin(async move { result })
    }

    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a [u8],
        _: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + 'a>> {
        self.record(Call::Write(
            url.to_string(),
            username.to_string(),
            password.to_vec(),
        ));
        let fail = self.fail_writes;
        Box::pin(async move {
            if fail {
                Err(anyhow::anyhow!("the keychain is locked"))
            } else {
                Ok(())
            }
        })
    }

    fn delete_credentials<'a>(
        &'a self,
        url: &'a str,
        _: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + 'a>> {
        self.record(Call::Delete(url.to_string()));
        Box::pin(async { Ok(()) })
    }
}

fn env_with(value: Option<&'static str>) -> impl Fn(&str) -> Option<String> + Send + Sync {
    move |name| {
        assert_eq!(name, "ALPHA_TOKEN");
        value.map(str::to_string)
    }
}

fn never_read(_: &str) -> Option<String> {
    panic!("no environment variable may be read")
}

async fn read<P: SlotSpec>(
    stored: Stored,
    env: &(dyn Fn(&str) -> Option<String> + Send + Sync),
    cx: &mut TestAppContext,
) -> Result<Option<String>, String> {
    let provider = FakeProvider::new(stored);
    let result = CredentialSlot::<P>::read_token(&*provider, env, &cx.to_async()).await;
    assert_eq!(
        provider.calls(),
        [Call::Read(P::CREDENTIAL_URL.to_string())]
    );
    result.map(|secret| secret.map(|secret| secret.expose().to_string()))
}

#[gpui::test]
async fn the_store_comes_first_then_the_environment(cx: &mut TestAppContext) {
    let env = env_with(Some("from-env"));
    let stored = read::<Alpha>(Stored::Text("  from-store \n"), &env, cx).await;
    assert_eq!(stored, Ok(Some("from-store".to_string())));
    let missing = read::<Alpha>(Stored::Missing, &env, cx).await;
    assert_eq!(missing, Ok(Some("from-env".to_string())));
    let neither = read::<Alpha>(Stored::Missing, &env_with(Some("  ")), cx).await;
    assert_eq!(neither, Ok(None));
    let unset = read::<Alpha>(Stored::Missing, &env_with(None), cx).await;
    assert_eq!(unset, Ok(None));
}

#[gpui::test]
async fn warn_and_fall_back_reads_the_environment_when_the_store_cannot_give_a_token(
    cx: &mut TestAppContext,
) {
    let env = env_with(Some("from-env"));
    let expected = Ok(Some("from-env".to_string()));
    for stored in [
        Stored::Bytes(Vec::new()),
        Stored::Text(" \t\n"),
        Stored::Bytes(vec![0xff, 0xfe, 0x00]),
        // Logs "could not read the Alpha token from the credential store".
        Stored::Fails("the keychain is locked"),
    ] {
        assert_eq!(read::<Alpha>(stored, &env, cx).await, expected);
    }
}

#[gpui::test]
async fn fail_returns_store_errors_redacted_and_never_reads_the_environment(
    cx: &mut TestAppContext,
) {
    let error = read::<Beta>(
        Stored::Fails("locked while reading beta-secret"),
        &never_read,
        cx,
    )
    .await
    .unwrap_err();
    assert_eq!(error, "locked while reading [beta]");
    assert!(!error.contains("beta-secret"));

    let not_text = read::<Beta>(Stored::Bytes(vec![0xff, 0xfe]), &never_read, cx).await;
    assert_eq!(not_text, Err(Beta::NOT_TEXT.to_string()));

    for stored in [
        Stored::Text("   "),
        Stored::Bytes(Vec::new()),
        Stored::Missing,
    ] {
        assert_eq!(read::<Beta>(stored, &never_read, cx).await, Ok(None));
    }
    let stored = read::<Beta>(Stored::Text(" beta-token "), &never_read, cx).await;
    assert_eq!(stored, Ok(Some("beta-token".to_string())));
}

#[gpui::test]
async fn a_stored_text_that_does_not_parse_reads_as_missing_in_fail_mode(cx: &mut TestAppContext) {
    let garbage = read::<Delta>(Stored::Text("garbage"), &never_read, cx).await;
    assert_eq!(garbage, Ok(None));
    let valid = read::<Delta>(Stored::Text(" tok-1 "), &never_read, cx).await;
    assert_eq!(valid, Ok(Some("tok-1".to_string())));
}

#[gpui::test]
async fn unparsable_stored_text_falls_back_to_the_environment(cx: &mut TestAppContext) {
    let env = env_with(Some("tok-env"));
    let fallback = read::<Epsilon>(Stored::Text("garbage"), &env, cx).await;
    assert_eq!(fallback, Ok(Some("tok-env".to_string())));
    let stored = read::<Epsilon>(Stored::Text("tok-store"), &env, cx).await;
    assert_eq!(stored, Ok(Some("tok-store".to_string())));
    let bad_env = read::<Epsilon>(Stored::Missing, &env_with(Some("garbage")), cx).await;
    assert_eq!(bad_env, Ok(None));
}

#[gpui::test]
async fn warn_and_fall_back_without_a_variable_reads_none(cx: &mut TestAppContext) {
    for stored in [Stored::Missing, Stored::Text(" "), Stored::Fails("locked")] {
        assert_eq!(read::<Zeta>(stored, &never_read, cx).await, Ok(None));
    }
    let stored = read::<Zeta>(Stored::Text("alpha-token"), &never_read, cx).await;
    assert_eq!(stored, Ok(Some("alpha-token".to_string())));
}

#[test]
fn the_default_read_error_drops_the_store_text() {
    struct Gamma;
    impl SlotSpec for Gamma {
        type Kind = BetaKind;
        type Client = str;
        const NAME: &'static str = "Gamma";
        const CREDENTIAL_URL: &'static str = "https://gamma.example";
        const CREDENTIAL_USER: &'static str = "gamma-user";
        const ENV_VAR: Option<&'static str> = None;
        const READ_ERRORS: ReadErrorMode = ReadErrorMode::Fail;
        const NOT_TEXT: &'static str = "the stored Gamma token is not text";
    }
    assert_eq!(
        Gamma::read_error("locked while reading gamma-secret"),
        "could not read the Gamma token from the credential store"
    );
}

#[gpui::test]
async fn store_writes_the_exact_url_user_and_bytes(cx: &mut TestAppContext) {
    let provider = FakeProvider::new(Stored::Missing);
    let secret = Secret::<AlphaKind>::new(" alpha-token ").unwrap();
    CredentialSlot::<Alpha>::store(&*provider, &secret, &cx.to_async())
        .await
        .unwrap();
    assert_eq!(
        provider.calls(),
        [Call::Write(
            "https://alpha.example".to_string(),
            "alpha-user".to_string(),
            b"alpha-token".to_vec(),
        )]
    );

    let failing = FakeProvider::failing_writes();
    let stored = CredentialSlot::<Alpha>::store(&*failing, &secret, &cx.to_async()).await;
    assert_eq!(stored.unwrap_err().to_string(), "the keychain is locked");
    // Nothing is kept: only the write was attempted, and the next read goes to the store.
    assert_eq!(
        failing.calls(),
        [Call::Write(
            "https://alpha.example".to_string(),
            "alpha-user".to_string(),
            b"alpha-token".to_vec(),
        )]
    );
    let read =
        CredentialSlot::<Alpha>::read_token(&*failing, &env_with(None), &cx.to_async()).await;
    assert!(read.unwrap().is_none());
    assert_eq!(
        failing.calls().last(),
        Some(&Call::Read("https://alpha.example".to_string()))
    );
}

#[gpui::test]
async fn clear_deletes_the_exact_url(cx: &mut TestAppContext) {
    let provider = FakeProvider::new(Stored::Missing);
    CredentialSlot::<Beta>::clear(&*provider, &cx.to_async())
        .await
        .unwrap();
    assert_eq!(
        provider.calls(),
        [Call::Delete("https://beta.example".to_string())]
    );
}

#[gpui::test]
async fn two_specs_never_share_a_global(cx: &mut TestAppContext) {
    let alpha = FakeProvider::new(Stored::Text("alpha-token"));
    let beta = FakeProvider::new(Stored::Text("beta-token"));
    cx.update(|cx| {
        CredentialSlot::<Alpha>::install_credentials_provider(alpha.clone(), cx);
        CredentialSlot::<Beta>::install_credentials_provider(beta.clone(), cx);
        CredentialSlot::<Alpha>::install_env(env_with(Some("alpha-env")), cx);
        // Beta reads no variable, so this installs nothing.
        CredentialSlot::<Beta>::install_env(never_read, cx);
        CredentialSlot::<Alpha>::install_client_factory(
            Arc::new(|secret: &Secret<AlphaKind>| Arc::from(format!("alpha {}", secret.expose()))),
            cx,
        );
    });
    assert!(
        cx.update(|cx| CredentialSlot::<Beta>::client_factory(cx))
            .is_none()
    );
    cx.update(|cx| {
        CredentialSlot::<Beta>::install_client_factory(
            Arc::new(|secret: &Secret<BetaKind>| Arc::from(format!("beta {}", secret.expose()))),
            cx,
        )
    });

    let (alpha_provider, alpha_env, alpha_factory) = cx.update(|cx| {
        (
            CredentialSlot::<Alpha>::credentials(cx),
            CredentialSlot::<Alpha>::env(cx),
            CredentialSlot::<Alpha>::client_factory(cx).unwrap(),
        )
    });
    let (beta_provider, beta_env, beta_factory) = cx.update(|cx| {
        (
            CredentialSlot::<Beta>::credentials(cx),
            CredentialSlot::<Beta>::env(cx),
            CredentialSlot::<Beta>::client_factory(cx).unwrap(),
        )
    });

    let alpha_secret =
        CredentialSlot::<Alpha>::read_token(&*alpha_provider, &*alpha_env, &cx.to_async())
            .await
            .unwrap()
            .unwrap();
    let beta_secret =
        CredentialSlot::<Beta>::read_token(&*beta_provider, &never_read, &cx.to_async())
            .await
            .unwrap()
            .unwrap();
    assert_eq!(&*alpha_factory(&alpha_secret), "alpha alpha-token");
    assert_eq!(&*beta_factory(&beta_secret), "beta beta-token");
    assert_eq!(
        alpha.calls(),
        [Call::Read("https://alpha.example".to_string())]
    );
    assert_eq!(
        beta.calls(),
        [Call::Read("https://beta.example".to_string())]
    );
    assert_eq!(alpha_env("ALPHA_TOKEN").as_deref(), Some("alpha-env"));
    // Beta's reader is the process environment, not Alpha's installed one.
    assert_ne!(beta_env("ALPHA_TOKEN").as_deref(), Some("alpha-env"));
}
