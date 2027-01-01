//! This machine's approval key in a window: the signer of person approvals, and the commands that
//! print the key, trust another machine's, enroll this machine's key as the root, re-enroll the
//! root and retire a key.
//!
//! Only a window process registers a signer ([`init_window`]); a headless engine host registers
//! none, so the engine never signs, and an app started attachable registers none either
//! ([`init_attached`]). The signer makes the key the first time a person approves
//! ([`load_or_create`]) and, since every signature is for a person's approve action, enrolls the
//! key as the self-signed root of the trusted approvers when they have no root yet
//! ([`enroll_root`]). A failed enrollment does not stop the approval; the next approve tries
//! again. A key store that cannot be used is [`SignError::NoKeyStore`], which the engine turns
//! into a request for a signature.
//!
//! `project: show approval key` prints [`key_line`]; `project: trust approval key` takes that
//! line, pasted at a window of another machine, checks it ([`parse_key_line`]) and only then
//! lists the key, signed into the chain by this machine's trusted key ([`trust_key_line`]).
//! `project: enroll approval key`, `project: re-enroll approval root` and `project: retire
//! approval key` ([`enroll_key`], [`re_enroll_key`], [`retire_key`]) take a [`PersonAtKeyboard`],
//! so only a person's action reaches them. The pure parts take the key store, the approvals
//! directory, the kind of process and the time, so tests run them with a fake store.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bongos_approvals_model::{
    ApprovalGrant, ApprovalSigner, ApprovalStatement, Method, SignError, SignedApproval,
    SignedGrant, key_id, sign_grant_with, sign_with,
};
use bongos_work_model::PersonAtKeyboard;
use chrono::{DateTime, Utc};
use futures::channel::{mpsc, oneshot};
use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _};
use gpui::{App, AppContext as _, Global, Task};

use crate::approvals_dir;
use crate::approvers::{
    Added, ApproverEntry, add_signed, enroll_root, re_enroll_root, retire_signed,
};
pub use crate::approvers::{Enrollment, ReEnrolled, Retired};
use crate::keys::{ApprovalKeyStore, KeyPair, KeyStoreError, load_or_create, process_store};

/// Which kind of process asks: a window, where a person acts; the headless engine host; a
/// person's own command at a terminal, which signs only its own statement explicitly (see
/// [`crate::person_command::acquire`]) and is not a window; or an app started attachable, which
/// an agent may drive and so never signs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessKind {
    Window,
    Headless,
    PersonCommand,
    Attached,
}

impl ProcessKind {
    /// Every kind of process.
    pub const ALL: [ProcessKind; 4] = [
        ProcessKind::Window,
        ProcessKind::Headless,
        ProcessKind::PersonCommand,
        ProcessKind::Attached,
    ];
}

/// A key store that can be used from any thread.
pub type SharedKeyStore = Arc<dyn ApprovalKeyStore + Send + Sync>;

/// Signs a person's approval with the person's key in `store`, making the key the first time.
pub struct KeyringSigner {
    store: SharedKeyStore,
    approvals_dir: PathBuf,
}

impl KeyringSigner {
    pub fn new(store: SharedKeyStore, approvals_dir: impl Into<PathBuf>) -> Self {
        Self {
            store,
            approvals_dir: approvals_dir.into(),
        }
    }
}

impl ApprovalSigner for KeyringSigner {
    /// Signs a person's approval (every caller consumed a [`PersonAtKeyboard`] first). When the
    /// trusted approvers have no root, the key becomes the root at the statement's time, under
    /// the lock; a write that fails is logged and tried again at the next approval.
    fn sign(
        &self,
        mut statement: ApprovalStatement,
    ) -> BoxFuture<'static, Result<SignedApproval, SignError>> {
        let store = self.store.clone();
        let dir = self.approvals_dir.clone();
        async move {
            let key = load_or_create(&*store, &dir, &statement.approver)
                .await
                .map_err(|error| match error {
                    KeyStoreError::Unavailable(_) => SignError::NoKeyStore(error.to_string()),
                    KeyStoreError::Lock(_) => SignError::Failed(error.to_string()),
                })?;
            enroll_on_approve(&dir, &key, &statement.approver, statement.at).await;
            statement.method = store.method();
            sign_with(key.pkcs8(), statement)
        }
        .boxed()
    }

    /// Signs a grant a person gave at a window (a confirmed move consumed a
    /// [`PersonAtKeyboard`]), with the same key and root enrollment as an approval.
    fn sign_grant(
        &self,
        grant: ApprovalGrant,
    ) -> BoxFuture<'static, Result<SignedGrant, SignError>> {
        let store = self.store.clone();
        let dir = self.approvals_dir.clone();
        async move {
            let key = load_or_create(&*store, &dir, &grant.approver)
                .await
                .map_err(|error| match error {
                    KeyStoreError::Unavailable(_) => SignError::NoKeyStore(error.to_string()),
                    KeyStoreError::Lock(_) => SignError::Failed(error.to_string()),
                })?;
            enroll_on_approve(&dir, &key, &grant.approver, grant.created_at).await;
            sign_grant_with(key.pkcs8(), grant)
        }
        .boxed()
    }
}

/// Enrolls `key` as the root when the trusted approvers have none; logs what could not be done.
pub(crate) async fn enroll_on_approve(
    dir: &Path,
    key: &KeyPair,
    approver: &str,
    at: DateTime<Utc>,
) {
    let dir = dir.to_path_buf();
    let key = key.clone();
    let approver = approver.to_string();
    let enrolled = smol::unblock(move || enroll_root(&dir, &key, &approver, at)).await;
    match enrolled {
        Ok(Enrollment::Enrolled(entry)) => log::info!(
            "approvals: enrolled the approval key {} of {} as the root",
            entry.key_id,
            entry.approver
        ),
        Ok(Enrollment::OtherRoot { root_key_id }) => log::info!(
            "approvals: this machine's approval key is not trusted; trust it from the machine of the root {root_key_id}"
        ),
        Ok(Enrollment::Pinned | Enrollment::AlreadyEnrolled) => {}
        Err(error) => log::error!(
            "approvals: cannot enroll this machine's approval key; the next approval tries again: {error}"
        ),
    }
}

/// The signer a process of `kind` registers: a [`KeyringSigner`] on `store` in a window, none in
/// a headless host (the engine never signs) and none in a person's command, which signs its one
/// statement through [`crate::person_command::acquire`] and never makes a key, and none in an
/// attachable app.
pub fn process_signer(
    kind: ProcessKind,
    store: SharedKeyStore,
    approvals_dir: &Path,
) -> Option<Arc<dyn ApprovalSigner>> {
    match kind {
        ProcessKind::Window => Some(Arc::new(KeyringSigner::new(store, approvals_dir))),
        ProcessKind::Headless | ProcessKind::PersonCommand | ProcessKind::Attached => None,
    }
}

/// The prefix of an approval key line; it versions the format.
const KEY_LINE_PREFIX: &str = "bak1";

/// The line `project: show approval key` prints for `approver`'s `key`:
/// `bak1.<key id>.<base64url(approver)>.<base64url(public key)>`, unpadded.
pub fn key_line(approver: &str, key: &KeyPair) -> String {
    format!(
        "{KEY_LINE_PREFIX}.{}.{}.{}",
        key.key_id(),
        URL_SAFE_NO_PAD.encode(approver),
        URL_SAFE_NO_PAD.encode(key.public_key())
    )
}

/// What a key line names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyLine {
    pub approver: String,
    pub key_id: String,
    pub public_key: Vec<u8>,
}

/// Reads a pasted [`key_line`] (surrounding whitespace ignored). Refused unless it has the
/// prefix and its four parts, names a person, holds a 32-byte Ed25519 public key, and its key id
/// is that key's.
pub fn parse_key_line(line: &str) -> Result<KeyLine, String> {
    let parts: Vec<&str> = line.trim().split('.').collect();
    let [prefix, id, approver, public_key] = parts.as_slice() else {
        return Err("an approval key line has four dot-separated parts".into());
    };
    if *prefix != KEY_LINE_PREFIX {
        return Err(format!(
            "an approval key line starts with {KEY_LINE_PREFIX}"
        ));
    }
    let approver = URL_SAFE_NO_PAD
        .decode(approver)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or("the approver's name is not readable")?;
    if approver.trim().is_empty() || approver.chars().any(char::is_control) {
        return Err("the approver's name is empty or holds control characters".into());
    }
    let public_key = URL_SAFE_NO_PAD
        .decode(public_key)
        .map_err(|_| "the public key is not readable".to_string())?;
    if public_key.len() != 32 {
        return Err("the public key is not an Ed25519 key".into());
    }
    if key_id(&public_key) != *id {
        return Err("the key id does not match the public key".into());
    }
    Ok(KeyLine {
        approver,
        key_id: id.to_string(),
        public_key,
    })
}

/// `approver`'s key line, the key made when the approver has none (see [`load_or_create`]).
pub async fn show_key_line<S: ApprovalKeyStore + ?Sized>(
    store: &S,
    approvals_dir: &Path,
    approver: &str,
) -> Result<String, KeyStoreError> {
    let key = load_or_create(store, approvals_dir, approver).await?;
    Ok(key_line(approver, &key))
}

/// Why a change to the trusted approvers was not made.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TrustError {
    #[error("changing the trusted approvers needs a person at a window, and this process has none")]
    NotAWindow,
    #[error("not an approval key line: {0}")]
    Malformed(String),
    #[error("this machine has no approval key; approve a change or enroll a key first")]
    NoKey,
    #[error(
        "agent input is not a person at the keyboard, so it cannot change the trusted approvers"
    )]
    NotAPerson,
    #[error("the approval key store is unavailable: {0}")]
    KeyStore(String),
    #[error("cannot change the trusted approvers: {0}")]
    Write(String),
}

impl From<KeyStoreError> for TrustError {
    fn from(error: KeyStoreError) -> Self {
        TrustError::KeyStore(error.to_string())
    }
}

impl From<io::Error> for TrustError {
    fn from(error: io::Error) -> Self {
        TrustError::Write(error.to_string())
    }
}

/// What trusting a key did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trusted {
    /// The key is now listed, signed into the chain by this machine's key.
    Added(ApproverEntry),
    /// The key already had a valid chain; nothing was written.
    AlreadyTrusted { key_id: String },
}

/// This machine's existing key of `approver`; never makes one (a new key is trusted by nothing).
async fn existing_key<S: ApprovalKeyStore + ?Sized>(
    store: &S,
    approver: &str,
) -> Result<KeyPair, TrustError> {
    store.load(approver).await?.ok_or(TrustError::NoKey)
}

/// `project: trust approval key` with the pasted `line`, by the person `approver` at a window of a
/// process of `kind`, at `now`: refused outside a window, and refused when the line does not
/// read, before anything is written. The new entry is signed by `approver`'s key in `store`,
/// which must already be trusted. A key with a valid chain is left as it is. Blocks on files, so
/// run it off the main thread.
pub async fn trust_key_line<S: ApprovalKeyStore + ?Sized>(
    person: PersonAtKeyboard,
    kind: ProcessKind,
    store: &S,
    approvals_dir: &Path,
    approver: &str,
    line: &str,
    now: DateTime<Utc>,
) -> Result<Trusted, TrustError> {
    if person.is_refused() {
        return Err(TrustError::NotAPerson);
    }
    if kind != ProcessKind::Window {
        return Err(TrustError::NotAWindow);
    }
    let line = parse_key_line(line).map_err(TrustError::Malformed)?;
    let signer = existing_key(store, approver).await?;
    let dir = approvals_dir.to_path_buf();
    let added = smol::unblock(move || {
        add_signed(&dir, &signer, &line.approver, &line.public_key, now)
            .map(|added| (added, line.key_id))
    })
    .await?;
    Ok(match added {
        (Added::Added(entry), _) => Trusted::Added(entry),
        (Added::AlreadyTrusted, key_id) => Trusted::AlreadyTrusted { key_id },
    })
}

/// `project: enroll approval key`: makes `approver`'s key when there is none and enrolls it as
/// the self-signed root when the trusted approvers have no root (see [`enroll_root`]).
pub async fn enroll_key<S: ApprovalKeyStore + ?Sized>(
    person: PersonAtKeyboard,
    kind: ProcessKind,
    store: &S,
    approvals_dir: &Path,
    approver: &str,
    now: DateTime<Utc>,
) -> Result<Enrollment, TrustError> {
    if person.is_refused() {
        return Err(TrustError::NotAPerson);
    }
    if kind != ProcessKind::Window {
        return Err(TrustError::NotAWindow);
    }
    let key = load_or_create(store, approvals_dir, approver).await?;
    let dir = approvals_dir.to_path_buf();
    let approver = approver.to_string();
    Ok(smol::unblock(move || enroll_root(&dir, &key, &approver, now)).await?)
}

/// `project: re-enroll approval root`: accepts the trusted approvers' current root as the pinned
/// root, signing the pin with `approver`'s key, which must be that root. The only way to change
/// the pin.
pub async fn re_enroll_key<S: ApprovalKeyStore + ?Sized>(
    person: PersonAtKeyboard,
    kind: ProcessKind,
    store: &S,
    approvals_dir: &Path,
    approver: &str,
    now: DateTime<Utc>,
) -> Result<ReEnrolled, TrustError> {
    if person.is_refused() {
        return Err(TrustError::NotAPerson);
    }
    if kind != ProcessKind::Window {
        return Err(TrustError::NotAWindow);
    }
    let key = existing_key(store, approver).await?;
    let dir = approvals_dir.to_path_buf();
    Ok(smol::unblock(move || re_enroll_root(&dir, &key, now)).await?)
}

/// `project: retire approval key`: retires the chained key `key_id` at `now`, with a retirement
/// entry signed by `approver`'s key, which must be trusted.
pub async fn retire_key<S: ApprovalKeyStore + ?Sized>(
    person: PersonAtKeyboard,
    kind: ProcessKind,
    store: &S,
    approvals_dir: &Path,
    approver: &str,
    key_id: &str,
    now: DateTime<Utc>,
) -> Result<Retired, TrustError> {
    if person.is_refused() {
        return Err(TrustError::NotAPerson);
    }
    if kind != ProcessKind::Window {
        return Err(TrustError::NotAWindow);
    }
    let signer = existing_key(store, approver).await?;
    let dir = approvals_dir.to_path_buf();
    let key_id = key_id.trim().to_string();
    Ok(smol::unblock(move || retire_signed(&dir, &signer, &key_id, now)).await?)
}

/// A request to the store on the main thread, answered with the store's future.
enum StoreRequest {
    Load(
        String,
        oneshot::Sender<BoxFuture<'static, Result<Option<KeyPair>, KeyStoreError>>>,
    ),
    Create(
        String,
        oneshot::Sender<BoxFuture<'static, Result<KeyPair, KeyStoreError>>>,
    ),
}

/// A key store that lives on the main thread (the system keyring is reached through the app),
/// usable from any thread: each call is passed to it and its answer awaited where it was made.
struct MainThreadStore {
    requests: mpsc::UnboundedSender<StoreRequest>,
    method: Method,
}

fn store_gone() -> KeyStoreError {
    KeyStoreError::Unavailable("the app is shutting down".into())
}

impl ApprovalKeyStore for MainThreadStore {
    fn load(&self, approver: &str) -> BoxFuture<'static, Result<Option<KeyPair>, KeyStoreError>> {
        let (reply, answer) = oneshot::channel();
        let sent = self
            .requests
            .unbounded_send(StoreRequest::Load(approver.to_string(), reply))
            .is_ok();
        async move {
            if !sent {
                return Err(store_gone());
            }
            answer.await.map_err(|_| store_gone())?.await
        }
        .boxed()
    }

    fn create(&self, approver: &str) -> BoxFuture<'static, Result<KeyPair, KeyStoreError>> {
        let (reply, answer) = oneshot::channel();
        let sent = self
            .requests
            .unbounded_send(StoreRequest::Create(approver.to_string(), reply))
            .is_ok();
        async move {
            if !sent {
                return Err(store_gone());
            }
            answer.await.map_err(|_| store_gone())?.await
        }
        .boxed()
    }

    fn method(&self) -> Method {
        self.method.clone()
    }
}

/// `store` served from the main thread to callers on any thread.
fn main_thread_store(store: Box<dyn ApprovalKeyStore>, cx: &mut App) -> SharedKeyStore {
    let method = store.method();
    let (requests, mut incoming) = mpsc::unbounded::<StoreRequest>();
    cx.spawn(async move |_| {
        while let Some(request) = incoming.next().await {
            match request {
                StoreRequest::Load(approver, reply) => {
                    reply.send(store.load(&approver)).ok();
                }
                StoreRequest::Create(approver, reply) => {
                    reply.send(store.create(&approver)).ok();
                }
            }
        }
    })
    .detach();
    Arc::new(MainThreadStore { requests, method })
}

/// This window process's key store and approvals directory.
struct WindowKeys {
    store: SharedKeyStore,
    approvals_dir: PathBuf,
}

impl Global for WindowKeys {}

/// Registers this window process's signer of person approvals, on its key store (the system
/// keyring, or the test store of a debug build). Call once, in a process with windows, never in
/// the headless engine host.
pub fn init_window(hooks: &bongos_project_repo::ProjectHooks, cx: &mut App) {
    let dir = approvals_dir(paths::data_dir());
    let store = main_thread_store(process_store(cx), cx);
    if let Some(signer) = window_signer(store, dir, cx) {
        hooks.approval_signer.set(signer);
    }
}

/// Keeps `store` and `dir` as this window process's keys and returns the signer a window
/// registers on them.
pub(crate) fn window_signer(
    store: SharedKeyStore,
    dir: PathBuf,
    cx: &mut App,
) -> Option<Arc<dyn ApprovalSigner>> {
    let signer = process_signer(ProcessKind::Window, store.clone(), &dir);
    cx.set_global(WindowKeys {
        store,
        approvals_dir: dir,
    });
    signer
}

/// Marks a process that runs a person's own command at a terminal.
struct PersonCommandProcess;

impl Global for PersonCommandProcess {}

/// Marks this process as a person's own command at a terminal: it registers no signer and signs
/// only its one statement through [`crate::person_command::acquire`]. Call once, at its start.
pub fn init_person_command(cx: &mut App) {
    cx.set_global(PersonCommandProcess);
}

/// Marks an app started attachable, which an agent may drive.
struct AttachedProcess;

impl Global for AttachedProcess {}

/// Marks this process as an app started attachable, in place of [`init_window`]: it registers
/// no signer and keeps no key store, so it never opens the keyring, never makes a key and never
/// reads the approvals directory. Every approval asks for a signature instead. Call once, at its
/// start.
pub fn init_attached(cx: &mut App) {
    cx.set_global(AttachedProcess);
}

/// Which kind of process this is: attachable once [`init_attached`] ran, a window once
/// [`init_window`] ran, a person's command once [`init_person_command`] ran, else headless.
pub fn process_kind(cx: &App) -> ProcessKind {
    if cx.has_global::<AttachedProcess>() {
        ProcessKind::Attached
    } else if cx.has_global::<WindowKeys>() {
        ProcessKind::Window
    } else if cx.has_global::<PersonCommandProcess>() {
        ProcessKind::PersonCommand
    } else {
        ProcessKind::Headless
    }
}

/// This window process's keys; none outside a window, and none in an attachable app even if
/// something kept keys there.
fn keys_of_window(cx: &App) -> Option<&WindowKeys> {
    match process_kind(cx) {
        ProcessKind::Window => cx.try_global::<WindowKeys>(),
        ProcessKind::Headless | ProcessKind::PersonCommand | ProcessKind::Attached => None,
    }
}

/// `project: show approval key` for `approver`: the line to paste on another machine.
pub fn show_approval_key(approver: String, cx: &App) -> Task<Result<String, KeyStoreError>> {
    let Some(keys) = keys_of_window(cx) else {
        return Task::ready(Err(KeyStoreError::Unavailable(
            "this process has no approval key store".into(),
        )));
    };
    let store = keys.store.clone();
    let dir = keys.approvals_dir.clone();
    cx.background_spawn(async move { show_key_line(&*store, &dir, &approver).await })
}

/// `project: confirm pairing`, once the person said yes: signs `request` with this machine's key
/// for its approver (made when missing) and returns the response line
/// (see [`crate::pairing::confirm_request`]). A refused `person` signs nothing: the "Yes" of the
/// modal before it is a keystroke agent input can send too.
pub fn confirm_pairing(
    person: &PersonAtKeyboard,
    request: ApprovalStatement,
    cx: &App,
) -> Task<Result<String, crate::pairing::ConfirmError>> {
    if person.is_refused() {
        return Task::ready(Err(crate::pairing::ConfirmError::NotAPerson));
    }
    let Some(keys) = keys_of_window(cx) else {
        return Task::ready(Err(crate::pairing::ConfirmError::KeyStore(
            KeyStoreError::Unavailable("this process has no approval key store".into()),
        )));
    };
    let store = keys.store.clone();
    let dir = keys.approvals_dir.clone();
    cx.background_spawn(
        async move { crate::pairing::confirm_request(&*store, &dir, request).await },
    )
}

/// This window's key store and approvals directory, or why there are none.
pub(crate) fn window_keys(cx: &App) -> Result<(SharedKeyStore, PathBuf), TrustError> {
    keys_of_window(cx)
        .map(|keys| (keys.store.clone(), keys.approvals_dir.clone()))
        .ok_or(TrustError::NotAWindow)
}

/// `project: trust approval key` with the pasted `line`, signed by the key of `approver`, the
/// person at the keyboard (see [`trust_key_line`]).
pub fn trust_approval_key(
    person: PersonAtKeyboard,
    approver: String,
    line: String,
    cx: &App,
) -> Task<Result<Trusted, TrustError>> {
    if person.is_refused() {
        return Task::ready(Err(TrustError::NotAPerson));
    }
    let kind = process_kind(cx);
    let (store, dir) = match window_keys(cx) {
        Ok(keys) => keys,
        Err(error) => return Task::ready(Err(error)),
    };
    cx.background_spawn(async move {
        trust_key_line(person, kind, &*store, &dir, &approver, &line, Utc::now()).await
    })
}

/// `project: enroll approval key` for `approver`, the person at the keyboard (see
/// [`enroll_key`]).
pub fn enroll_approval_key(
    person: PersonAtKeyboard,
    approver: String,
    cx: &App,
) -> Task<Result<Enrollment, TrustError>> {
    if person.is_refused() {
        return Task::ready(Err(TrustError::NotAPerson));
    }
    let kind = process_kind(cx);
    let (store, dir) = match window_keys(cx) {
        Ok(keys) => keys,
        Err(error) => return Task::ready(Err(error)),
    };
    cx.background_spawn(async move {
        enroll_key(person, kind, &*store, &dir, &approver, Utc::now()).await
    })
}

/// `project: re-enroll approval root` for `approver`, the person at the keyboard (see
/// [`re_enroll_key`]).
pub fn re_enroll_approval_root(
    person: PersonAtKeyboard,
    approver: String,
    cx: &App,
) -> Task<Result<ReEnrolled, TrustError>> {
    if person.is_refused() {
        return Task::ready(Err(TrustError::NotAPerson));
    }
    let kind = process_kind(cx);
    let (store, dir) = match window_keys(cx) {
        Ok(keys) => keys,
        Err(error) => return Task::ready(Err(error)),
    };
    cx.background_spawn(async move {
        re_enroll_key(person, kind, &*store, &dir, &approver, Utc::now()).await
    })
}

/// `project: retire approval key` of `key_id`, signed by the key of `approver`, the person at
/// the keyboard (see [`retire_key`]).
pub fn retire_approval_key(
    person: PersonAtKeyboard,
    approver: String,
    key_id: String,
    cx: &App,
) -> Task<Result<Retired, TrustError>> {
    if person.is_refused() {
        return Task::ready(Err(TrustError::NotAPerson));
    }
    let kind = process_kind(cx);
    let (store, dir) = match window_keys(cx) {
        Ok(keys) => keys,
        Err(error) => return Task::ready(Err(error)),
    };
    cx.background_spawn(async move {
        retire_key(person, kind, &*store, &dir, &approver, &key_id, Utc::now()).await
    })
}
