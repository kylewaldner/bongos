//! Secrets: read from their sources (the environment, the keychain, a file) into buffers zeroed
//! on drop, and the writer's cache of the secrets a live variable references.
//!
//! A value is never written, logged, put in a report or exported: [`SecretValue`] prints as
//! `<redacted>`, messages name only the secret and the sources looked in, and the cache lives in
//! memory only, from the writer's `started` to its `drain`.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bongos_project_profile_model::requirements::SecretSource;
use credentials_provider::CredentialsProvider;
use futures::future::Either;
use gpui::{App, AsyncApp, BackgroundExecutor};
use zeroize::Zeroizing;

use crate::machine_facts::MachineFacts;
use crate::verify::{Answer, within};

pub fn init(_cx: &mut App) {}

/// The keychain entry of secret `name` of `project`.
pub fn keychain_url(project: &str, name: &str) -> String {
    format!("bongos-project-secret://{project}/{name}")
}

/// A resolved secret, in memory zeroed on drop. Its `Debug` never shows the value.
pub struct SecretValue(Zeroizing<Vec<u8>>);

impl SecretValue {
    /// The value, `None` when it is empty.
    pub fn new(bytes: Zeroizing<Vec<u8>>) -> Option<Self> {
        (!bytes.is_empty()).then_some(Self(bytes))
    }

    /// The value as an environment variable's: the one place it leaves the zeroed buffer, for
    /// the lane's process environment.
    pub fn to_env_value(&self) -> String {
        String::from_utf8_lossy(&self.0).into_owned()
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretValue(<redacted>)")
    }
}

/// What looking for a secret found.
#[derive(Debug)]
pub enum Resolved {
    Found {
        value: SecretValue,
        source: SecretSource,
    },
    /// Every source failed; each is named, with why when it is more than "not there".
    Missing { tried: Vec<String> },
}

/// Reads secrets of one project from the sources a profile names, each source with its own
/// deadline; a source that fails passes to the next.
#[derive(Clone)]
pub struct SecretReader {
    pub project: String,
    pub facts: Arc<dyn MachineFacts>,
    pub credentials: Arc<dyn CredentialsProvider>,
    pub executor: BackgroundExecutor,
    pub deadline: Duration,
}

impl SecretReader {
    /// The first source of `sources` that holds a non-empty value of `name`.
    pub async fn resolve(&self, name: &str, sources: &[SecretSource], cx: &AsyncApp) -> Resolved {
        let mut tried = Vec::new();
        for source in sources {
            let found = match source {
                SecretSource::Env => self.facts.env_var(name).and_then(SecretValue::new),
                SecretSource::Keychain => match self.keychain(name, cx).await {
                    Ok(value) => value,
                    Err(why) => {
                        tried.push(format!("keychain ({why})"));
                        continue;
                    }
                },
                SecretSource::File(path) => match self.file(path).await {
                    Ok(value) => value,
                    Err(why) => {
                        tried.push(format!("{} ({why})", source.label()));
                        continue;
                    }
                },
                SecretSource::Unknown(_) => None,
            };
            match found {
                Some(value) => {
                    return Resolved::Found {
                        value,
                        source: source.clone(),
                    };
                }
                None => tried.push(source.label()),
            }
        }
        Resolved::Missing { tried }
    }

    async fn keychain(&self, name: &str, cx: &AsyncApp) -> Result<Option<SecretValue>, String> {
        let url = keychain_url(&self.project, name);
        let read = self.credentials.read_credentials(&url, cx);
        let timer = self.executor.timer(self.deadline);
        match futures::future::select(read, timer).await {
            Either::Left((Ok(Some((_, bytes))), _)) => Ok(SecretValue::new(Zeroizing::new(bytes))),
            Either::Left((Ok(None), _)) => Ok(None),
            Either::Left((Err(_), _)) => Err("unavailable".to_string()),
            Either::Right(_) => Err(format!("no answer within {} ms", self.deadline.as_millis())),
        }
    }

    async fn file(&self, path: &str) -> Result<Option<SecretValue>, String> {
        let owned = path.to_string();
        let answer = within(
            &self.facts,
            &self.executor,
            self.deadline,
            Path::new(path),
            move |_| read_secret_file(Path::new(&owned)),
        )
        .await;
        match answer {
            Answer::Given(Ok(bytes)) => Ok(SecretValue::new(bytes)),
            Answer::Given(Err(why)) => Err(why),
            Answer::NoAnswer => Err(format!("no answer within {} ms", self.deadline.as_millis())),
            Answer::Stopped => Err("the read stopped".to_string()),
        }
    }
}

/// Reads a secret file into a zeroed buffer: it must be a regular file nobody but its owner
/// can read. A trailing line end is dropped.
pub(crate) fn read_secret_file(path: &Path) -> Result<Zeroizing<Vec<u8>>, String> {
    use std::io::Read as _;
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Zeroizing::new(Vec::new()));
        }
        Err(_) => return Err("cannot be read".to_string()),
    };
    if !metadata.is_file() {
        return Err("not a regular file".to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if metadata.permissions().mode() & 0o044 != 0 {
            return Err("readable by group or others".to_string());
        }
    }
    let file = std::fs::File::open(path).map_err(|_| "cannot be read".to_string())?;
    let length = usize::try_from(metadata.len()).map_err(|_| "too large".to_string())?;
    // The buffer is sized once and read into in place, at most `length` bytes: it never grows,
    // so no copy of the value is left in memory that is not zeroed.
    let mut bytes = Zeroizing::new(vec![0u8; length]);
    let mut file = file.take(metadata.len());
    let mut filled = 0;
    while filled < length {
        match file.read(&mut bytes[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err("cannot be read".to_string()),
        }
    }
    bytes.truncate(filled);
    while matches!(bytes.last(), Some(b'\n' | b'\r')) {
        bytes.pop();
    }
    Ok(bytes)
}

/// Hands out a ticket to every resolution, unique in the process, so that only the latest one
/// of a project's cache, and never one begun before a drain, stores its values.
static TICKETS: AtomicU64 = AtomicU64::new(1);

/// The writer's resolved secrets, by project, in memory only. A project is in the cache from
/// the writer's `started` to its `drain`; dropping an entry zeroes its values.
#[derive(Default)]
pub struct SecretCache {
    entries: Mutex<HashMap<String, CacheEntry>>,
}

struct CacheEntry {
    ticket: u64,
    values: BTreeMap<String, SecretValue>,
}

impl fmt::Debug for SecretCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let entries = self.lock();
        f.debug_map()
            .entries(
                entries
                    .iter()
                    .map(|(project, entry)| (project, entry.values.keys().collect::<Vec<_>>())),
            )
            .finish()
    }
}

impl SecretCache {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, CacheEntry>> {
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// Starts keeping the secrets of `project`.
    pub fn open(&self, project: &str) {
        self.lock()
            .entry(project.to_string())
            .or_insert_with(|| CacheEntry {
                ticket: TICKETS.fetch_add(1, Ordering::SeqCst),
                values: BTreeMap::new(),
            });
    }

    /// Drops the secrets of `project`; their memory is zeroed.
    pub fn close(&self, project: &str) {
        let removed = self.lock().remove(project);
        drop(removed);
    }

    /// Begins a resolution for `project`; `None` when the project is not kept.
    pub fn begin(&self, project: &str) -> Option<u64> {
        let mut entries = self.lock();
        let entry = entries.get_mut(project)?;
        entry.ticket = TICKETS.fetch_add(1, Ordering::SeqCst);
        Some(entry.ticket)
    }

    /// Keeps `values` as the secrets of `project` when `ticket` is its latest resolution;
    /// otherwise they are dropped (and zeroed).
    pub fn store(&self, project: &str, ticket: u64, values: BTreeMap<String, SecretValue>) -> bool {
        let mut entries = self.lock();
        match entries.get_mut(project) {
            Some(entry) if entry.ticket == ticket => {
                entry.values = values;
                true
            }
            _ => false,
        }
    }

    /// The value of secret `name` of `project` for a lane's environment.
    pub fn env_value(&self, project: &str, name: &str) -> Option<String> {
        self.lock()
            .get(project)?
            .values
            .get(name)
            .map(SecretValue::to_env_value)
    }

    /// The names of the secrets kept for `project`.
    pub fn names(&self, project: &str) -> Vec<String> {
        self.lock()
            .get(project)
            .map(|entry| entry.values.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Whether `project` is kept.
    pub fn is_open(&self, project: &str) -> bool {
        self.lock().contains_key(project)
    }
}
