//! Test fixtures of the Slack engine, for its own tests and those of other crates: an in-memory
//! credential store and a connected service over the fake Slack.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::anyhow;
use bongos_slack_model::fake::FakeSlack;
use bongos_slack_model::render::FixedOffset;
use bongos_slack_model::scopes::SCOPES;
use bongos_slack_model::types::UserId;
use bongos_slack_model::{AuthInfo, SlackApi, SlackToken};
use chrono::{DateTime, Utc};
use credentials_provider::CredentialsProvider;
use futures::FutureExt as _;
use gpui::{AsyncApp, BorrowAppContext as _, Entity, TestAppContext};
use settings::{Settings as _, SettingsStore};

use crate::SlackSettings;
use crate::client::install_client_factory;
use crate::connection::{self, CREDENTIAL_URL, CREDENTIAL_USER, Connection};
use crate::service::SlackService;

pub const TOKEN: &str = "xoxp-1111-2222-TESTSECRET";

type Local<'a, T> = Pin<Box<dyn Future<Output = anyhow::Result<T>> + 'a>>;

#[derive(Default)]
pub struct FakeCredentials {
    pub entries: Mutex<HashMap<String, (String, Vec<u8>)>>,
    pub fail_write: AtomicBool,
    /// A failing write quotes the secret in its error, as a careless store might.
    pub echo_secret: AtomicBool,
    pub fail_delete: AtomicBool,
    pub reads: AtomicUsize,
    pub deletes: AtomicUsize,
}

impl FakeCredentials {
    pub fn secret(&self) -> Option<(String, Vec<u8>)> {
        self.entries.lock().unwrap().get(CREDENTIAL_URL).cloned()
    }

    pub fn store(&self, secret: &str) {
        self.entries.lock().unwrap().insert(
            CREDENTIAL_URL.to_string(),
            (CREDENTIAL_USER.to_string(), secret.as_bytes().to_vec()),
        );
    }
}

impl CredentialsProvider for FakeCredentials {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        _: &'a AsyncApp,
    ) -> Local<'a, Option<(String, Vec<u8>)>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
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
            if self.fail_write.load(Ordering::SeqCst) {
                if self.echo_secret.load(Ordering::SeqCst) {
                    return Err(anyhow!(
                        "keychain locked for {}",
                        String::from_utf8_lossy(password)
                    ));
                }
                return Err(anyhow!("keychain locked"));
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
        self.deletes.fetch_add(1, Ordering::SeqCst);
        async move {
            if self.fail_delete.load(Ordering::SeqCst) {
                return Err(anyhow!("keychain locked"));
            }
            self.entries.lock().unwrap().remove(url);
            Ok(())
        }
        .boxed_local()
    }
}

pub fn auth_info(team_id: &str, scopes: &[&str]) -> AuthInfo {
    AuthInfo {
        team: "Acme".to_string(),
        team_id: team_id.to_string(),
        url: "https://acme.slack.com/".to_string(),
        user: "kyle".to_string(),
        user_id: UserId("U0001".to_string()),
        scopes: scopes.iter().map(|scope| scope.to_string()).collect(),
    }
}

/// One hour east of UTC, so the local time differs from UTC.
pub const ZONE: FixedOffset = FixedOffset(3600);

pub struct Fixture {
    _root: tempfile::TempDir,
    pub dir: PathBuf,
    pub credentials: Arc<FakeCredentials>,
    pub fake: FakeSlack,
    pub service: Entity<SlackService>,
}

pub fn set_enabled(enabled: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.slack.get_or_insert_default().enabled = Some(enabled)
            });
        });
    });
}

/// A connected service (unless `connected` is false) with `slack.enabled` on, the token in the
/// in-memory store and the fake as the client.
pub fn setup(connected: bool, cx: &mut TestAppContext) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("slack");
    if connected {
        let connection = Connection::new(
            &auth_info("T1", SCOPES),
            SlackToken::parse(TOKEN).unwrap().kind(),
            DateTime::<Utc>::from_timestamp(1_000_000, 0).unwrap(),
        );
        connection::write_connection(&dir, &connection).unwrap();
    }
    let credentials = Arc::new(FakeCredentials::default());
    if connected {
        credentials.store(TOKEN);
    }
    let fake = FakeSlack::new();
    let service = cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        SlackSettings::register(cx);
        connection::install(dir.clone(), cx);
        connection::install_credentials_provider(credentials.clone(), cx);
        let client = fake.clone();
        install_client_factory(
            Arc::new(move |_: &SlackToken| Arc::new(client.clone()) as Arc<dyn SlackApi>),
            cx,
        );
        let clock = cx
            .background_executor()
            .scheduler_executor()
            .scheduler()
            .clock();
        SlackService::install(clock, Arc::new(ZONE), cx)
    });
    set_enabled(true, cx);
    Fixture {
        _root: root,
        dir,
        credentials,
        fake,
        service,
    }
}
