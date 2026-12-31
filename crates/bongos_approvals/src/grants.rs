//! `project: grant approval` and `project: revoke approval grant`: a person at a window signs a
//! grant, an advance approval of named open changes or of a class of changes until it expires,
//! and sends it to the host; and revokes a live one.
//!
//! A grant is signed at the window with this machine's approval key ([`KeyringSigner`]), dated at
//! the clock's now, and sent as one `RepoCommand::AddGrant`; the host verifies and stores it and
//! serializes grant writes. Nothing is kept here: a send that fails shows its error and leaves no
//! file, lock or marker behind. Signing needs a [`PersonAtKeyboard`] in a window process, so no
//! headless or agent path can create a grant. A machine whose store holds no key for the person
//! cannot sign and offers pairing instead ([`GRANT_PAIRING_OFFER`]); nothing is signed or sent.
//!
//! Revoking lists the live grants read from the project's `approval-grants` namespace (revoked and
//! expired ones left out) with each expiry, and sends one `RepoCommand::RevokeGrant`.
//!
//! The pure parts take the clock, the key store, the kind of process and the host, so tests run
//! them with fakes.

use anyhow::Result;
use bongos_approvals_model::{
    ApprovalGrant, ApprovalSigner as _, AuthorKind, GrantScope, SignError, SignedGrant,
};
use bongos_project_repo::{
    APPROVAL_GRANTS_NAMESPACE, ProjectRepo, RepoCommand, RepoError,
};
use bongos_work_model::PersonAtKeyboard;
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::{App, AppContext as _, Task};
use serde::Deserialize;

use crate::keys::{ApprovalKeyStore as _, KeyStoreError};
use crate::window::{
    KeyringSigner, ProcessKind, SharedKeyStore, TrustError, process_kind, window_keys,
};

/// How long a grant lasts when the person picks no expiry.
pub const DEFAULT_EXPIRY: Duration = Duration::hours(24);

/// What the flow says when this machine has no approval key to sign a grant with.
pub const GRANT_PAIRING_OFFER: &str = "This machine has no approval key for you, so it cannot \
                                       sign a grant. Pair with a machine that has your key.";

/// What `project: revoke approval grant` says when no grant is live.
pub const NO_LIVE_GRANTS: &str = "There are no live approval grants to revoke";

/// A source of the time, injected so tests read none from the wall clock.
pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

/// The wall clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// Where a grant command is sent: the project's host.
pub trait GrantHost: Send + Sync {
    /// Sends one `AddGrant` or `RevokeGrant`; `now` is the clock's now.
    fn send(&self, command: RepoCommand, now: DateTime<Utc>) -> BoxFuture<'static, Result<()>>;

    /// Whether approvals are given on this engine; while they are not (the project's authority
    /// gives them in a verified window elsewhere) no grant is signed or sent.
    fn approvals_here(&self) -> bool {
        true
    }
}

impl GrantHost for ProjectRepo {
    /// Goes through the repo's own grant writes, which use this process's writer when it holds
    /// one and the host's sink otherwise.
    fn send(&self, command: RepoCommand, now: DateTime<Utc>) -> BoxFuture<'static, Result<()>> {
        let repo = self.clone();
        async move {
            match command {
                RepoCommand::AddGrant { signed } => repo.add_grant(&signed, now).await,
                RepoCommand::RevokeGrant { grant_id } => repo.revoke_grant(&grant_id, now).await,
                other => Err(anyhow::anyhow!("not a grant command: {other:?}")),
            }
        }
        .boxed()
    }

    fn approvals_here(&self) -> bool {
        ProjectRepo::approvals_here(self)
    }
}

/// An open change a grant can name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenChange {
    pub change_id: String,
    pub name: String,
}

/// One line of the scope picker and the scope it grants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeOption {
    pub label: String,
    pub scope: GrantScope,
}

/// The scope picker's lines: each open change by name, then each class of author, limited to
/// `within_task` when one is given.
pub fn scope_options(open: &[OpenChange], within_task: Option<&str>) -> Vec<ScopeOption> {
    let mut options: Vec<ScopeOption> = open
        .iter()
        .map(|change| ScopeOption {
            label: format!("Change: {}", change.name),
            scope: GrantScope::Changes(vec![change.change_id.clone()]),
        })
        .collect();
    let within = within_task
        .map(|task| format!(" within task {task}"))
        .unwrap_or_default();
    for (kind, words) in [(AuthorKind::Person, "person"), (AuthorKind::Agent, "agent")] {
        options.push(ScopeOption {
            label: format!("Class: every change by a {words}{within}"),
            scope: GrantScope::Class {
                author_kind: kind,
                within_task: within_task.map(str::to_string),
            },
        });
    }
    options
}

/// What a person asked to grant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantRequest {
    pub grant_id: String,
    pub project_id: String,
    pub approver: String,
    pub scope: GrantScope,
    /// When the grant ends; [`DEFAULT_EXPIRY`] after the clock's now when `None`.
    pub expires_at: Option<DateTime<Utc>>,
}

/// A new grant id: 128 random bits in hex.
pub fn fresh_grant_id() -> Result<String, SignError> {
    use ring::rand::{SecureRandom as _, SystemRandom};
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| SignError::Failed("no random bytes for a grant id".into()))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Why a grant was not made.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GrantError {
    #[error("an approval grant needs a person at a window, and this process has none")]
    NotAWindow,
    #[error("agent input is not a person at the keyboard, so it cannot grant an approval")]
    NotAPerson,
    #[error("an approval grant must name at least one change")]
    EmptyScope,
    #[error("the grant would expire at or before now")]
    AlreadyExpired,
    #[error("{GRANT_PAIRING_OFFER}")]
    OfferPairing,
    #[error("signing the grant failed: {0}")]
    Sign(String),
    #[error("the host did not take the grant: {0}")]
    Send(String),
    /// The project's authority gives approvals elsewhere.
    #[error("{}", RepoError::ApprovalsDeferred)]
    Deferred,
}

impl From<TrustError> for GrantError {
    fn from(error: TrustError) -> Self {
        match error {
            TrustError::NotAWindow => GrantError::NotAWindow,
            TrustError::NotAPerson => GrantError::NotAPerson,
            other => GrantError::Sign(other.to_string()),
        }
    }
}

/// `project: grant approval`: signs the grant `request` asks for with the key of its approver in
/// `store`, dated at `clock`'s now, and sends it as one `AddGrant`. Refused outside a window; with
/// no key for the approver it offers pairing and signs and sends nothing. A failed send is
/// returned and nothing is kept. While the project's authority gives approvals elsewhere it is
/// refused ([`GrantError::Deferred`]) before anything is signed or sent.
pub async fn grant_approval(
    person: PersonAtKeyboard,
    kind: ProcessKind,
    store: SharedKeyStore,
    approvals_dir: &std::path::Path,
    host: &dyn GrantHost,
    clock: &dyn Clock,
    request: GrantRequest,
) -> Result<SignedGrant, GrantError> {
    if person.is_refused() {
        return Err(GrantError::NotAPerson);
    }
    if kind != ProcessKind::Window {
        return Err(GrantError::NotAWindow);
    }
    if !host.approvals_here() {
        return Err(GrantError::Deferred);
    }
    if matches!(&request.scope, GrantScope::Changes(changes) if changes.is_empty()) {
        return Err(GrantError::EmptyScope);
    }
    let now = clock.now();
    let expires_at = request.expires_at.unwrap_or(now + DEFAULT_EXPIRY);
    if expires_at <= now {
        return Err(GrantError::AlreadyExpired);
    }
    // The signer would make a key that nothing trusts; a grant is signed only with an existing one.
    match store.load(&request.approver).await {
        Ok(Some(_)) => {}
        Ok(None) | Err(KeyStoreError::Unavailable(_)) => return Err(GrantError::OfferPairing),
        Err(error) => return Err(GrantError::Sign(error.to_string())),
    }
    let grant = ApprovalGrant {
        grant_id: request.grant_id,
        project_id: request.project_id,
        approver: request.approver,
        key_id: String::new(),
        scope: request.scope,
        created_at: now,
        expires_at,
    };
    let signed = KeyringSigner::new(store, approvals_dir)
        .sign_grant(grant)
        .await
        .map_err(|error| match error {
            SignError::NoKeyStore(_) => GrantError::OfferPairing,
            other => GrantError::Sign(other.to_string()),
        })?;
    host.send(
        RepoCommand::AddGrant {
            signed: signed.to_line(),
        },
        now,
    )
    .await
    .map_err(|error| GrantError::Send(format!("{error:#}")))?;
    Ok(signed)
}

/// A grant that is still in force, as the revoke picker lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveGrant {
    pub grant_id: String,
    pub approver: String,
    pub scope: GrantScope,
    pub expires_at: DateTime<Utc>,
}

impl LiveGrant {
    /// The picker line: who granted what, and when it expires.
    pub fn label(&self) -> String {
        let scope = match &self.scope {
            GrantScope::Changes(changes) => format!("{} change(s)", changes.len()),
            GrantScope::Class {
                author_kind,
                within_task,
            } => {
                let kind = match author_kind {
                    AuthorKind::Person => "person",
                    AuthorKind::Agent => "agent",
                };
                match within_task {
                    Some(task) => format!("every {kind} change within task {task}"),
                    None => format!("every {kind} change"),
                }
            }
        };
        format!(
            "{} by {}, expires {}",
            scope,
            self.approver,
            self.expires_at.to_rfc3339_opts(SecondsFormat::Secs, true)
        )
    }
}

/// The stored form of an entry of the grants namespace.
#[derive(Deserialize)]
struct StoredGrant {
    line: Option<String>,
    revoked_at: Option<String>,
}

/// The grants among the namespace's `entries` that are live at `now`: stored under their own id,
/// not revoked and not expired. Soonest expiry first.
pub fn live_grants(entries: Vec<(String, toml::Value)>, now: DateTime<Utc>) -> Vec<LiveGrant> {
    let mut live: Vec<LiveGrant> = entries
        .into_iter()
        .filter_map(|(id, value)| {
            let stored: StoredGrant = value.try_into().ok()?;
            if stored.revoked_at.is_some() {
                return None;
            }
            let signed = SignedGrant::from_line(&stored.line?).ok()?;
            let grant = signed.grant;
            (grant.grant_id == id && grant.expires_at > now).then(|| LiveGrant {
                grant_id: id,
                approver: grant.approver,
                scope: grant.scope,
                expires_at: grant.expires_at,
            })
        })
        .collect();
    live.sort_by(|a, b| (a.expires_at, &a.grant_id).cmp(&(b.expires_at, &b.grant_id)));
    live
}

/// The live grants of `repo` at `clock`'s now, read from its `approval-grants` namespace.
pub fn read_live_grants(repo: &ProjectRepo, clock: &dyn Clock) -> Result<Vec<LiveGrant>> {
    let state = repo
        .state()
        .ok_or_else(|| anyhow::anyhow!("the project's state store is not open"))?;
    let entries = state.read(|read| read.kv(APPROVAL_GRANTS_NAMESPACE).scan(""))?;
    Ok(live_grants(entries, clock.now()))
}

/// What the revoke picker shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RevokeMenu {
    /// No grant is live: say so, show no picker.
    Empty(&'static str),
    Pick(Vec<LiveGrant>),
}

pub fn revoke_menu(live: Vec<LiveGrant>) -> RevokeMenu {
    if live.is_empty() {
        RevokeMenu::Empty(NO_LIVE_GRANTS)
    } else {
        RevokeMenu::Pick(live)
    }
}

/// `project: revoke approval grant` of the grant the person picked: one `RevokeGrant`. A failed
/// send is returned.
pub async fn revoke_approval_grant(
    host: &dyn GrantHost,
    clock: &dyn Clock,
    grant_id: &str,
) -> Result<(), GrantError> {
    host.send(
        RepoCommand::RevokeGrant {
            grant_id: grant_id.to_string(),
        },
        clock.now(),
    )
    .await
    .map_err(|error| GrantError::Send(format!("{error:#}")))
}

/// `project: grant approval` in a window: the person at the keyboard signs `request` with this
/// window's key and the host takes it.
pub fn grant_approval_in_window(
    person: PersonAtKeyboard,
    repo: ProjectRepo,
    request: GrantRequest,
    cx: &App,
) -> Task<Result<SignedGrant, GrantError>> {
    if person.is_refused() {
        return Task::ready(Err(GrantError::NotAPerson));
    }
    let kind = process_kind(cx);
    let (store, dir) = match window_keys(cx) {
        Ok(keys) => keys,
        Err(error) => return Task::ready(Err(error.into())),
    };
    cx.background_spawn(async move {
        grant_approval(person, kind, store, &dir, &repo, &SystemClock, request).await
    })
}

/// `project: revoke approval grant` of `grant_id` on `repo`'s host.
pub fn revoke_approval_grant_in_window(
    repo: ProjectRepo,
    grant_id: String,
    cx: &App,
) -> Task<Result<(), GrantError>> {
    cx.background_spawn(async move { revoke_approval_grant(&repo, &SystemClock, &grant_id).await })
}
