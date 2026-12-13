//! Where this machine's approval key lives, and making it exactly once.
//!
//! A key store keeps one Ed25519 key per approver as PKCS#8 bytes. [`SystemKeyStore`] keeps it in
//! the system keyring; debug builds can use [`FileKeyStore`] instead, chosen by
//! [`TEST_KEY_DIR_VAR`]. [`load_or_create`] makes the key the first time it is needed; two
//! processes doing so at once still make only one, because the second rereads the store under the
//! approvals directory's lock before creating anything.

use std::fmt;
use std::path::Path;

use bongos_approvals_model::{Method, SignError, generate_pkcs8, key_id, public_key};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::{App, AsyncApp};

use crate::lock_keys;

/// The environment variable naming a directory for [`FileKeyStore`] (debug builds only).
pub const TEST_KEY_DIR_VAR: &str = "BONGOS_APPROVAL_TEST_KEY_DIR";

/// Why the key store could not be used.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum KeyStoreError {
    /// The store could not be reached, or refused the request; nothing was written.
    #[error("the approval key store is unavailable: {0}")]
    Unavailable(String),
    /// The approvals directory's lock could not be taken.
    #[error("cannot lock the approval keys: {0}")]
    Lock(String),
}

/// An approval key: its PKCS#8 bytes with the public key and key id derived from them.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyPair {
    pkcs8: Vec<u8>,
    public_key: Vec<u8>,
    key_id: String,
}

impl KeyPair {
    /// The key held in `pkcs8`, which must be an Ed25519 key.
    pub fn from_pkcs8(pkcs8: Vec<u8>) -> Result<Self, SignError> {
        let public_key = public_key(&pkcs8)?;
        Ok(Self {
            key_id: key_id(&public_key),
            public_key,
            pkcs8,
        })
    }

    /// A newly generated key.
    pub fn generate() -> Result<Self, SignError> {
        Self::from_pkcs8(generate_pkcs8()?)
    }

    pub fn pkcs8(&self) -> &[u8] {
        &self.pkcs8
    }

    pub fn public_key(&self) -> &[u8] {
        &self.public_key
    }

    pub fn key_id(&self) -> &str {
        &self.key_id
    }
}

impl fmt::Debug for KeyPair {
    // The private key is never printed.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyPair")
            .field("key_id", &self.key_id)
            .finish_non_exhaustive()
    }
}

/// Stored bytes that are not a key make the store unusable rather than being replaced.
fn stored_key(pkcs8: Vec<u8>) -> Result<KeyPair, KeyStoreError> {
    KeyPair::from_pkcs8(pkcs8).map_err(|error| {
        KeyStoreError::Unavailable(format!("the stored approval key is unusable: {error}"))
    })
}

fn generated_key() -> Result<KeyPair, KeyStoreError> {
    KeyPair::generate().map_err(|error| KeyStoreError::Unavailable(error.to_string()))
}

/// A place that keeps one approval key per approver.
pub trait ApprovalKeyStore {
    /// The key of `approver`, or `None` when it has none.
    fn load(&self, approver: &str) -> BoxFuture<'static, Result<Option<KeyPair>, KeyStoreError>>;
    /// Makes and keeps a new key for `approver`, replacing any it had. Callers go through
    /// [`load_or_create`], which only calls this when the approver has no key.
    fn create(&self, approver: &str) -> BoxFuture<'static, Result<KeyPair, KeyStoreError>>;
    /// How statements signed with this store's keys are marked.
    fn method(&self) -> Method;
}

/// The key of `approver` in `store`, made when it has none. Only the key is made; nothing is
/// trusted by it until it is enrolled.
///
/// When the store has no key, the exclusive lock on `keys.lock` in `approvals_dir` is taken, the
/// store is read again and the key is made only if it is still missing, so concurrent callers
/// (in this process or another) make one key. The operating system releases the lock when its
/// holder exits. A store error returns [`KeyStoreError::Unavailable`] and writes nothing.
pub async fn load_or_create<S: ApprovalKeyStore + ?Sized>(
    store: &S,
    approvals_dir: &Path,
    approver: &str,
) -> Result<KeyPair, KeyStoreError> {
    if let Some(key) = store.load(approver).await? {
        return Ok(key);
    }
    let dir = approvals_dir.to_path_buf();
    let lock = smol::unblock(move || lock_keys(&dir))
        .await
        .map_err(|error| KeyStoreError::Lock(error.to_string()))?;
    let result = match store.load(approver).await {
        Ok(Some(key)) => Ok(key),
        Ok(None) => store.create(approver).await,
        Err(error) => Err(error),
    };
    drop(lock);
    result
}

/// The keyring entry of `approver`'s key.
pub fn keyring_url(approver: &str) -> String {
    format!("bongos-approval-key:{approver}")
}

/// The system keyring.
pub struct SystemKeyStore {
    cx: AsyncApp,
}

impl SystemKeyStore {
    pub fn new(cx: &App) -> Self {
        Self { cx: cx.to_async() }
    }
}

impl ApprovalKeyStore for SystemKeyStore {
    fn load(&self, approver: &str) -> BoxFuture<'static, Result<Option<KeyPair>, KeyStoreError>> {
        let read = self
            .cx
            .update(|cx| cx.read_credentials(&keyring_url(approver)));
        async move {
            match read.await {
                Ok(Some((_, pkcs8))) => stored_key(pkcs8).map(Some),
                Ok(None) => Ok(None),
                Err(error) => Err(KeyStoreError::Unavailable(error.to_string())),
            }
        }
        .boxed()
    }

    fn create(&self, approver: &str) -> BoxFuture<'static, Result<KeyPair, KeyStoreError>> {
        let key = match generated_key() {
            Ok(key) => key,
            Err(error) => return futures::future::ready(Err(error)).boxed(),
        };
        let write = self
            .cx
            .update(|cx| cx.write_credentials(&keyring_url(approver), approver, key.pkcs8()));
        async move {
            write
                .await
                .map_err(|error| KeyStoreError::Unavailable(error.to_string()))?;
            Ok(key)
        }
        .boxed()
    }

    fn method(&self) -> Method {
        Method::Keyring
    }
}

/// An in-memory store for tests. While [`FakeKeyStore::set_unavailable`] is on, every call
/// fails with [`KeyStoreError::Unavailable`] and changes nothing.
#[derive(Default)]
pub struct FakeKeyStore {
    keys: std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>,
    unavailable: std::sync::atomic::AtomicBool,
    created: std::sync::atomic::AtomicUsize,
}

impl FakeKeyStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_unavailable(&self, unavailable: bool) {
        self.unavailable
            .store(unavailable, std::sync::atomic::Ordering::SeqCst);
    }

    /// How many keys [`ApprovalKeyStore::create`] has made.
    pub fn created(&self) -> usize {
        self.created.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many approvers have a key.
    pub fn len(&self) -> usize {
        self.keys.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn check(&self) -> Result<(), KeyStoreError> {
        if self.unavailable.load(std::sync::atomic::Ordering::SeqCst) {
            Err(KeyStoreError::Unavailable(
                "the test store is switched off".into(),
            ))
        } else {
            Ok(())
        }
    }

    fn load_now(&self, approver: &str) -> Result<Option<KeyPair>, KeyStoreError> {
        self.check()?;
        let pkcs8 = self
            .keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(approver)
            .cloned();
        pkcs8.map(stored_key).transpose()
    }

    fn create_now(&self, approver: &str) -> Result<KeyPair, KeyStoreError> {
        self.check()?;
        let key = generated_key()?;
        self.keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(approver.to_string(), key.pkcs8().to_vec());
        self.created
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(key)
    }
}

impl ApprovalKeyStore for FakeKeyStore {
    fn load(&self, approver: &str) -> BoxFuture<'static, Result<Option<KeyPair>, KeyStoreError>> {
        futures::future::ready(self.load_now(approver)).boxed()
    }

    fn create(&self, approver: &str) -> BoxFuture<'static, Result<KeyPair, KeyStoreError>> {
        futures::future::ready(self.create_now(approver)).boxed()
    }

    fn method(&self) -> Method {
        Method::Keyring
    }
}

impl<S: ApprovalKeyStore + ?Sized> ApprovalKeyStore for std::sync::Arc<S> {
    fn load(&self, approver: &str) -> BoxFuture<'static, Result<Option<KeyPair>, KeyStoreError>> {
        (**self).load(approver)
    }

    fn create(&self, approver: &str) -> BoxFuture<'static, Result<KeyPair, KeyStoreError>> {
        (**self).create(approver)
    }

    fn method(&self) -> Method {
        (**self).method()
    }
}

/// Whether this build has [`FileKeyStore`]: debug builds only.
pub fn file_store_compiled() -> bool {
    cfg!(debug_assertions)
}

/// A store of key files in one directory, for automated runs of debug builds. Its statements
/// are marked [`Method::TestStore`].
#[cfg(debug_assertions)]
pub struct FileKeyStore {
    dir: std::path::PathBuf,
}

#[cfg(debug_assertions)]
impl FileKeyStore {
    pub fn new(dir: impl Into<std::path::PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The file of `approver`'s key: its name hex-encoded, so any approver name is a safe name.
    fn path(&self, approver: &str) -> std::path::PathBuf {
        let name: String = approver.bytes().map(|byte| format!("{byte:02x}")).collect();
        self.dir.join(format!("{name}.pkcs8"))
    }
}

#[cfg(debug_assertions)]
impl ApprovalKeyStore for FileKeyStore {
    fn load(&self, approver: &str) -> BoxFuture<'static, Result<Option<KeyPair>, KeyStoreError>> {
        let path = self.path(approver);
        smol::unblock(move || match std::fs::read(&path) {
            Ok(pkcs8) => stored_key(pkcs8).map(Some),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(KeyStoreError::Unavailable(error.to_string())),
        })
        .boxed()
    }

    fn create(&self, approver: &str) -> BoxFuture<'static, Result<KeyPair, KeyStoreError>> {
        let path = self.path(approver);
        smol::unblock(move || {
            let key = generated_key()?;
            crate::write_atomically(&path, key.pkcs8())
                .map_err(|error| KeyStoreError::Unavailable(error.to_string()))?;
            Ok(key)
        })
        .boxed()
    }

    fn method(&self) -> Method {
        Method::TestStore
    }
}

/// The directory [`FileKeyStore`] should use, from the value of [`TEST_KEY_DIR_VAR`]; always
/// `None` in release builds.
pub fn test_key_dir(value: Option<std::ffi::OsString>) -> Option<std::path::PathBuf> {
    if !file_store_compiled() {
        return None;
    }
    value
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
}

/// This process's key store: in a debug build with [`TEST_KEY_DIR_VAR`] set, a [`FileKeyStore`]
/// in that directory; otherwise the system keyring.
pub fn process_store(cx: &App) -> Box<dyn ApprovalKeyStore> {
    #[cfg(debug_assertions)]
    if let Some(dir) = test_key_dir(std::env::var_os(TEST_KEY_DIR_VAR)) {
        return Box::new(FileKeyStore::new(dir));
    }
    Box::new(SystemKeyStore::new(cx))
}
