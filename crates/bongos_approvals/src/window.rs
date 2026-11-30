//! This machine's approval key in a window: the signer of person approvals, and the two commands
//! that print the key and trust another machine's.
//!
//! Only a window process registers a signer ([`init_window`]); a headless engine host registers
//! none, so the engine never signs. The signer makes the key the first time a person approves
//! ([`load_or_create`]); the key is not added to the trusted approvers by that. A key store that
//! cannot be used is [`SignError::NoKeyStore`], which the engine turns into a request for a
//! signature while signed approvals are enforced.
//!
//! `project: show approval key` prints [`key_line`]; `project: trust approval key` takes that
//! line, pasted at a window of another machine, checks it ([`parse_key_line`]) and only then lists
//! the key in the trusted approvers file ([`trust_key_line`]). The pure parts take the key store,
//! the approvals directory, the kind of process and the time, so tests run them with a fake store.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bongos_approvals_model::{
    ApprovalSigner, ApprovalStatement, Method, SignError, SignedApproval, key_id, sign_with,
};
use chrono::{DateTime, Utc};
use futures::channel::{mpsc, oneshot};
use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _};
use gpui::{App, AppContext as _, Global, Task};

use crate::approvals_dir;
use crate::approvers::{ApproverEntry, FileApprovers};
use crate::keys::{ApprovalKeyStore, KeyPair, KeyStoreError, load_or_create, process_store};

/// Which kind of process asks: a window, where a person acts, or the headless engine host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessKind {
    Window,
    Headless,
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
            statement.method = store.method();
            sign_with(key.pkcs8(), statement)
        }
        .boxed()
    }
}

/// The signer a process of `kind` registers: a [`KeyringSigner`] on `store` in a window, none in
/// a headless host.
pub fn process_signer(
    kind: ProcessKind,
    store: SharedKeyStore,
    approvals_dir: &Path,
) -> Option<Arc<dyn ApprovalSigner>> {
    match kind {
        ProcessKind::Window => Some(Arc::new(KeyringSigner::new(store, approvals_dir))),
        ProcessKind::Headless => None,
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

/// Why a key was not trusted.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TrustError {
    #[error("trusting an approval key needs a person at a window, and this process has none")]
    NotAWindow,
    #[error("not an approval key line: {0}")]
    Malformed(String),
    #[error("cannot write the trusted approvers: {0}")]
    Write(String),
}

/// What trusting a key did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trusted {
    /// The key is now listed.
    Added(ApproverEntry),
    /// The key was already listed; nothing was written.
    AlreadyTrusted { key_id: String },
}

/// `project: trust approval key` with the pasted `line`, in a process of `kind`, at `now`: refused
/// outside a window, and refused when the line does not read, before anything is written. A key
/// already listed is left as it is. Blocks, so call it off the main thread.
pub fn trust_key_line(
    kind: ProcessKind,
    approvals_dir: &Path,
    line: &str,
    now: DateTime<Utc>,
) -> Result<Trusted, TrustError> {
    if kind != ProcessKind::Window {
        return Err(TrustError::NotAWindow);
    }
    let line = parse_key_line(line).map_err(TrustError::Malformed)?;
    // The chain signature is added once entries are chained to the root.
    let entry = ApproverEntry {
        approver: line.approver,
        key_id: line.key_id,
        public_key: line.public_key,
        added_at: now,
        retired_at: None,
        signed_by: String::new(),
        chain_signature: Vec::new(),
    };
    match FileApprovers::add(approvals_dir, entry.clone()) {
        Ok(_) => Ok(Trusted::Added(entry)),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(Trusted::AlreadyTrusted {
            key_id: entry.key_id,
        }),
        Err(error) => Err(TrustError::Write(error.to_string())),
    }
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
pub fn init_window(cx: &mut App) {
    let dir = approvals_dir(paths::data_dir());
    let store = main_thread_store(process_store(cx), cx);
    if let Some(signer) = process_signer(ProcessKind::Window, store.clone(), &dir) {
        bongos_project_repo::ApprovalSigners::set(signer);
    }
    cx.set_global(WindowKeys {
        store,
        approvals_dir: dir,
    });
}

/// Which kind of process this is: a window once [`init_window`] ran, else headless.
pub fn process_kind(cx: &App) -> ProcessKind {
    if cx.has_global::<WindowKeys>() {
        ProcessKind::Window
    } else {
        ProcessKind::Headless
    }
}

/// `project: show approval key` for `approver`: the line to paste on another machine.
pub fn show_approval_key(approver: String, cx: &App) -> Task<Result<String, KeyStoreError>> {
    let Some(keys) = cx.try_global::<WindowKeys>() else {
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
/// (see [`crate::pairing::confirm_request`]).
pub fn confirm_pairing(
    request: ApprovalStatement,
    cx: &App,
) -> Task<Result<String, crate::pairing::ConfirmError>> {
    let Some(keys) = cx.try_global::<WindowKeys>() else {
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

/// `project: trust approval key` with the pasted `line` (see [`trust_key_line`]).
pub fn trust_approval_key(line: String, cx: &App) -> Task<Result<Trusted, TrustError>> {
    let kind = process_kind(cx);
    let dir = approvals_dir(paths::data_dir());
    cx.background_spawn(async move { trust_key_line(kind, &dir, &line, Utc::now()) })
}
