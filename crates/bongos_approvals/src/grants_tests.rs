//! The grant commands, with the in-memory key store (never a keyring), a recording host, and a
//! fake clock every time is an offset from.

use std::sync::{Arc, Mutex};

use anyhow::Result;
use bongos_approvals_model::{
    ApprovalGrant, AuthorKind, FixedApprovers, FixedKey, GrantScope, SignedGrant, sign_grant_with,
    verify_grant,
};
use bongos_project_repo::RepoCommand;
use bongos_work_model::PersonAtKeyboard;
use chrono::{DateTime, Duration, Utc};
use futures::FutureExt as _;
use futures::executor::block_on;
use futures::future::BoxFuture;
use tempfile::TempDir;

use crate::grants::{
    Clock, DEFAULT_EXPIRY, GRANT_PAIRING_OFFER, GrantError, GrantHost, GrantRequest, LiveGrant,
    NO_LIVE_GRANTS, RevokeMenu, grant_approval, live_grants, revoke_menu,
};
use crate::keys::{ApprovalKeyStore as _, FakeKeyStore, KeyPair};
use crate::window::{ProcessKind, SharedKeyStore};

/// A clock that reads what it was set to.
struct FakeClock(DateTime<Utc>);

impl FakeClock {
    fn new() -> Self {
        Self(DateTime::<Utc>::UNIX_EPOCH + Duration::days(1000))
    }
}

impl Clock for FakeClock {
    fn now(&self) -> DateTime<Utc> {
        self.0
    }
}

/// A host that records what it is sent.
#[derive(Default)]
struct RecordingHost {
    sent: Mutex<Vec<RepoCommand>>,
    /// When set, every send fails with this message and records nothing.
    failure: Option<String>,
    /// When set, the host answers that approvals are given elsewhere (a github authority).
    approvals_elsewhere: bool,
}

impl GrantHost for RecordingHost {
    fn send(&self, command: RepoCommand, _now: DateTime<Utc>) -> BoxFuture<'static, Result<()>> {
        if let Some(message) = &self.failure {
            return futures::future::ready(Err(anyhow::anyhow!(message.clone()))).boxed();
        }
        self.sent.lock().unwrap().push(command);
        futures::future::ready(Ok(())).boxed()
    }

    fn approvals_here(&self) -> bool {
        !self.approvals_elsewhere
    }
}

fn request(scope: GrantScope) -> GrantRequest {
    GrantRequest {
        grant_id: "grant-1".to_string(),
        project_id: "project-1".to_string(),
        approver: "Kyle".to_string(),
        scope,
        expires_at: None,
    }
}

fn store_with_key() -> (Arc<FakeKeyStore>, KeyPair) {
    let store = Arc::new(FakeKeyStore::new());
    let key = block_on(store.create("Kyle")).unwrap();
    (store, key)
}

fn person() -> PersonAtKeyboard {
    PersonAtKeyboard::for_test()
}

fn class() -> GrantScope {
    GrantScope::Class {
        author_kind: AuthorKind::Agent,
        within_task: Some("g1".to_string()),
    }
}

#[test]
fn a_grant_is_signed_with_the_window_key_and_sent_to_the_host() {
    let dir = TempDir::new().unwrap();
    let clock = FakeClock::new();
    let (store, key) = store_with_key();
    let host = RecordingHost::default();
    let shared: SharedKeyStore = store;

    let signed = block_on(grant_approval(
        person(),
        ProcessKind::Window,
        shared,
        dir.path(),
        &host,
        &clock,
        request(class()),
    ))
    .unwrap();

    let sent = host.sent.lock().unwrap();
    assert_eq!(sent.len(), 1, "one command, one write");
    let RepoCommand::AddGrant { signed: line } = &sent[0] else {
        panic!("expected AddGrant, got {:?}", sent[0]);
    };
    assert_eq!(*line, signed.to_line());
    let parsed = SignedGrant::from_line(line).unwrap();
    assert_eq!(parsed.grant.created_at, clock.now());
    assert_eq!(parsed.grant.scope, class());
    assert_eq!(parsed.grant.key_id, key.key_id());
    let trusted = FixedApprovers::new(vec![FixedKey::trusted("Kyle", key.public_key().to_vec())]);
    verify_grant(&parsed, &trusted).expect("the grant verifies against the signing key");
}

#[test]
fn the_default_expiry_is_twenty_four_hours_after_the_clock() {
    let dir = TempDir::new().unwrap();
    let clock = FakeClock::new();
    let (store, _) = store_with_key();
    let host = RecordingHost::default();
    let shared: SharedKeyStore = store;

    let signed = block_on(grant_approval(
        person(),
        ProcessKind::Window,
        shared,
        dir.path(),
        &host,
        &clock,
        request(GrantScope::Changes(vec!["c1".to_string()])),
    ))
    .unwrap();

    assert_eq!(DEFAULT_EXPIRY, Duration::hours(24));
    assert_eq!(signed.grant.expires_at, clock.now() + Duration::hours(24));
}

/// A stored grant entry, as the engine keeps it.
fn entry(signed: &SignedGrant, revoked_at: Option<DateTime<Utc>>) -> (String, toml::Value) {
    let mut table = toml::Table::new();
    table.insert("line".into(), toml::Value::String(signed.to_line()));
    if let Some(at) = revoked_at {
        table.insert("revoked_at".into(), toml::Value::String(at.to_rfc3339()));
    }
    (signed.grant.grant_id.clone(), toml::Value::Table(table))
}

#[test]
fn revoke_lists_only_live_grants_and_says_so_when_there_are_none() {
    let clock = FakeClock::new();
    let now = clock.now();
    let key = KeyPair::generate().unwrap();
    let grant = |id: &str, created: Duration, expires: Duration| {
        sign_grant_with(
            key.pkcs8(),
            ApprovalGrant {
                grant_id: id.to_string(),
                project_id: "project-1".to_string(),
                approver: "Kyle".to_string(),
                key_id: String::new(),
                scope: class(),
                created_at: now + created,
                expires_at: now + expires,
            },
        )
        .unwrap()
    };
    let live_late = grant("live-late", Duration::hours(-1), Duration::hours(5));
    let live_soon = grant("live-soon", Duration::hours(-1), Duration::hours(2));
    let expired = grant("expired", Duration::hours(-3), Duration::hours(-1));
    let revoked = grant("revoked", Duration::hours(-1), Duration::hours(9));

    let entries = vec![
        entry(&live_late, None),
        entry(&expired, None),
        entry(&revoked, Some(now)),
        entry(&live_soon, None),
    ];
    let live = live_grants(entries, now);
    let ids: Vec<&str> = live.iter().map(|grant| grant.grant_id.as_str()).collect();
    assert_eq!(ids, ["live-soon", "live-late"]);
    assert_eq!(live[0].expires_at, now + Duration::hours(2));
    assert!(live[0].label().contains("expires"));

    match revoke_menu(live) {
        RevokeMenu::Pick(items) => assert_eq!(items.len(), 2),
        other => panic!("expected a picker, got {other:?}"),
    }
    let none: Vec<LiveGrant> = live_grants(vec![entry(&expired, None)], now);
    assert_eq!(revoke_menu(none), RevokeMenu::Empty(NO_LIVE_GRANTS));
}

#[test]
fn a_grant_needs_a_person_at_a_window() {
    let dir = TempDir::new().unwrap();
    let clock = FakeClock::new();
    let (store, _) = store_with_key();
    let host = RecordingHost::default();
    let shared: SharedKeyStore = store.clone();

    let error = block_on(grant_approval(
        person(),
        ProcessKind::Headless,
        shared,
        dir.path(),
        &host,
        &clock,
        request(class()),
    ))
    .unwrap_err();

    assert_eq!(error, GrantError::NotAWindow);
    assert!(host.sent.lock().unwrap().is_empty(), "nothing is sent");
    assert_eq!(store.created(), 1, "only the test's own key exists");
}

#[test]
fn a_store_without_a_key_offers_pairing_instead_of_signing() {
    let dir = TempDir::new().unwrap();
    let clock = FakeClock::new();
    let store = Arc::new(FakeKeyStore::new());
    let host = RecordingHost::default();
    let shared: SharedKeyStore = store.clone();

    let error = block_on(grant_approval(
        person(),
        ProcessKind::Window,
        shared,
        dir.path(),
        &host,
        &clock,
        request(class()),
    ))
    .unwrap_err();

    assert_eq!(error, GrantError::OfferPairing);
    assert!(error.to_string().contains(GRANT_PAIRING_OFFER));
    assert!(host.sent.lock().unwrap().is_empty(), "nothing is sent");
    assert_eq!(store.created(), 0, "no key is made for the grant");
}

#[test]
fn a_failed_send_is_returned_and_nothing_is_stored() {
    let dir = TempDir::new().unwrap();
    let clock = FakeClock::new();
    let (store, _) = store_with_key();
    let host = RecordingHost {
        failure: Some("the host is gone".to_string()),
        ..RecordingHost::default()
    };
    let shared: SharedKeyStore = store;

    let error = block_on(grant_approval(
        person(),
        ProcessKind::Window,
        shared,
        dir.path(),
        &host,
        &clock,
        request(class()),
    ))
    .unwrap_err();

    assert_eq!(error, GrantError::Send("the host is gone".to_string()));
    assert!(host.sent.lock().unwrap().is_empty(), "nothing is sent");
}

// While the project's authority gives approvals elsewhere, a window's grant is refused with the
// deferred message: nothing is signed (no key is even read) and nothing is sent.
#[test]
fn a_grant_is_refused_while_approvals_are_deferred() {
    let dir = TempDir::new().unwrap();
    let clock = FakeClock::new();
    let (store, _) = store_with_key();
    let host = RecordingHost {
        approvals_elsewhere: true,
        ..RecordingHost::default()
    };
    let shared: SharedKeyStore = store;

    let refused = block_on(grant_approval(
        person(),
        ProcessKind::Window,
        shared,
        dir.path(),
        &host,
        &clock,
        request(class()),
    ))
    .unwrap_err();

    assert_eq!(refused, GrantError::Deferred);
    assert_eq!(
        refused.to_string(),
        bongos_project_repo::RepoError::ApprovalsDeferred.to_string()
    );
    assert!(host.sent.lock().unwrap().is_empty());
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
}

#[test]
fn a_refused_marker_grants_nothing() {
    let dir = TempDir::new().unwrap();
    let clock = FakeClock::new();
    let (store, _) = store_with_key();
    let host = RecordingHost::default();
    let shared: SharedKeyStore = store.clone();

    let refused = block_on(grant_approval(
        PersonAtKeyboard::for_test_refused(),
        ProcessKind::Window,
        shared.clone(),
        dir.path(),
        &host,
        &clock,
        request(class()),
    ))
    .unwrap_err();

    assert_eq!(refused, GrantError::NotAPerson);
    assert!(host.sent.lock().unwrap().is_empty(), "nothing is sent");
    assert_eq!(store.created(), 1, "only the test's own key exists");
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());

    // A marker that is not refused signs and sends as before.
    block_on(grant_approval(
        person(),
        ProcessKind::Window,
        shared,
        dir.path(),
        &host,
        &clock,
        request(class()),
    ))
    .unwrap();
    assert_eq!(host.sent.lock().unwrap().len(), 1);
}

#[test]
fn deferred_grant_refusal_text_is_pinned() {
    assert_eq!(
        GrantError::Deferred.to_string(),
        "approvals are deferred under github authority; release the task by hand at a window"
    );
}
