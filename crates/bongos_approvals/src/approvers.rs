//! The trusted approvers file, `approvers.toml` in the approvals directory, and the root pin,
//! `approvers-root.toml` beside it.
//!
//! Each `[[key]]` entry lists one approval key: who it belongs to, its key id and base64 public
//! key, when it was added, and the key id and signature that chain it to the root. An entry with
//! `retired_at` set retires a key listed before it. Keys are never removed. The first entry is
//! the root, signed by its own key; every other entry is signed by a key already trusted (see
//! [`bongos_approvals_model::verify_chain`]), so a plain appended line trusts nothing.
//!
//! The root pin names the root this machine accepted, signed by that root. Approvers whose root
//! differs from the pin trust no key ([`KeyLookup::RootChanged`]) until the person re-enrolls.
//!
//! Every change happens while holding the approvals directory's lock, reads both files again
//! after taking it, and rewrites a file atomically. A file that cannot be parsed is renamed aside
//! to `<name>.corrupt-<n>` (the lowest unused `n`) and logged; a corrupt approvers file reads as
//! an empty list, a corrupt pin as a pin no root matches.

use std::io;
use std::path::{Path, PathBuf};

pub use bongos_approvals_model::ApproverEntry;
use bongos_approvals_model::{
    Chain, KeyLookup, RootPin, TrustedApprovers, fingerprint_entries, key_id, sign_entry,
    verify_chain,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::keys::KeyPair;
use crate::{lock_keys, write_atomically};

/// The name of the trusted approvers file in the approvals directory.
pub const APPROVERS_FILE: &str = "approvers.toml";

/// The name of the root pin file in the approvals directory.
pub const ROOT_PIN_FILE: &str = "approvers-root.toml";

/// One `[[key]]` entry as written.
#[derive(Debug, Serialize, Deserialize)]
struct EntryRecord {
    approver: String,
    key_id: String,
    #[serde(with = "base64_bytes")]
    public_key: Vec<u8>,
    added_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retired_at: Option<DateTime<Utc>>,
    signed_by: String,
    #[serde(with = "base64_bytes")]
    chain_signature: Vec<u8>,
}

impl From<EntryRecord> for ApproverEntry {
    fn from(record: EntryRecord) -> Self {
        ApproverEntry {
            approver: record.approver,
            key_id: record.key_id,
            public_key: record.public_key,
            added_at: record.added_at,
            retired_at: record.retired_at,
            signed_by: record.signed_by,
            chain_signature: record.chain_signature,
        }
    }
}

impl From<&ApproverEntry> for EntryRecord {
    fn from(entry: &ApproverEntry) -> Self {
        EntryRecord {
            approver: entry.approver.clone(),
            key_id: entry.key_id.clone(),
            public_key: entry.public_key.clone(),
            added_at: entry.added_at,
            retired_at: entry.retired_at,
            signed_by: entry.signed_by.clone(),
            chain_signature: entry.chain_signature.clone(),
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ApproversFile {
    #[serde(default)]
    key: Vec<EntryRecord>,
}

/// The root pin as written.
#[derive(Debug, Serialize, Deserialize)]
struct PinRecord {
    root_key_id: String,
    #[serde(with = "base64_bytes")]
    public_key: Vec<u8>,
    pinned_at: DateTime<Utc>,
    #[serde(with = "base64_bytes")]
    signature: Vec<u8>,
}

mod base64_bytes {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64;
    use serde::{Deserialize as _, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&BASE64.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(deserializer)?;
        BASE64.decode(text).map_err(serde::de::Error::custom)
    }
}

/// The path of the trusted approvers file in `approvals_dir`.
pub fn approvers_path(approvals_dir: &Path) -> PathBuf {
    approvals_dir.join(APPROVERS_FILE)
}

/// The path of the root pin file in `approvals_dir`.
pub fn root_pin_path(approvals_dir: &Path) -> PathBuf {
    approvals_dir.join(ROOT_PIN_FILE)
}

/// What is known about the pinned root.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Pin {
    /// No root was pinned yet.
    #[default]
    None,
    /// The pinned root.
    Pinned(RootPin),
    /// The pin file could not be read; no root matches it.
    Unreadable,
}

/// The trusted approvers listed in one approvals directory, as read at one time: the entries,
/// the keys among them with a valid chain to the root, and the pinned root.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileApprovers {
    entries: Vec<ApproverEntry>,
    chain: Chain,
    pin: Pin,
}

impl FileApprovers {
    /// Approvers from `entries` and `pin`, as if read from a directory.
    pub fn new(entries: Vec<ApproverEntry>, pin: Pin) -> Self {
        Self {
            chain: verify_chain(&entries),
            entries,
            pin,
        }
    }

    /// Reads the list and the pin in `approvals_dir`, holding its lock; a missing file is an
    /// empty list or no pin, and a corrupt one is renamed aside. Blocks, so call it off the main
    /// thread.
    pub fn load(approvals_dir: &Path) -> io::Result<Self> {
        let _lock = lock_keys(approvals_dir)?;
        read(approvals_dir)
    }

    pub fn entries(&self) -> &[ApproverEntry] {
        &self.entries
    }

    pub fn chain(&self) -> &Chain {
        &self.chain
    }

    pub fn pin(&self) -> &Pin {
        &self.pin
    }

    /// Whether the chain's root is not the pinned one: a root with no pin, a pin another root or
    /// no root, or a pin that does not verify. A root with no pin counts as changed, so deleting
    /// the pin and writing a new self-signed root trusts nothing; [`enroll_root`] pins the root
    /// after a crash between its two writes, reading the chain itself.
    pub fn root_changed(&self) -> bool {
        match &self.pin {
            Pin::None => self.chain.root_key_id().is_some(),
            Pin::Unreadable => true,
            Pin::Pinned(pin) => {
                !pin.is_valid() || self.chain.root_key_id() != Some(pin.root_key_id.as_str())
            }
        }
    }

    /// Whether `key_id` is trusted (chained, not retired at `at`) and the root is the pinned one.
    pub fn trusts_at(&self, key_id: &str, at: DateTime<Utc>) -> bool {
        !self.root_changed() && self.chain.trusts_at(key_id, at)
    }
}

impl TrustedApprovers for FileApprovers {
    /// [`KeyLookup::RootChanged`] for every key while the root is not the pinned one; otherwise
    /// what the chain knows: trusted or retired for a chained key, no valid chain for a key that
    /// is only listed, unknown for one that is not.
    fn lookup(&self, id: &str, _at: DateTime<Utc>) -> KeyLookup {
        if self.root_changed() {
            return KeyLookup::RootChanged;
        }
        self.chain.lookup(id)
    }

    /// See [`fingerprint_entries`]: every field of every entry, each with its length in front.
    fn fingerprint(&self) -> String {
        fingerprint_entries(&self.entries)
    }

    /// The key id of the chain's valid root.
    fn root_key_id(&self) -> Option<String> {
        self.chain.root_key_id().map(str::to_string)
    }
}

/// The trusted approvers file of one approvals directory as it is at each question: read again
/// every time, so a key another process enrolled or retired counts at once. A file that cannot
/// be read trusts no one, so nothing verifies and changes wait.
pub struct LiveApprovers {
    dir: PathBuf,
}

impl LiveApprovers {
    pub fn new(approvals_dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: approvals_dir.into(),
        }
    }

    fn current(&self) -> FileApprovers {
        FileApprovers::load(&self.dir).unwrap_or_else(|error| {
            log::error!(
                "approvals: cannot read the trusted approvers in {}: {error}",
                self.dir.display()
            );
            FileApprovers::default()
        })
    }
}

impl TrustedApprovers for LiveApprovers {
    fn lookup(&self, id: &str, at: DateTime<Utc>) -> KeyLookup {
        self.current().lookup(id, at)
    }

    fn fingerprint(&self) -> String {
        self.current().fingerprint()
    }

    fn root_key_id(&self) -> Option<String> {
        self.current().root_key_id()
    }
}

/// What enrolling this machine's key as the root did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Enrollment {
    /// The list had no root: the key is now the self-signed root, and pinned.
    Enrolled(ApproverEntry),
    /// The key is the root already and the root was not pinned yet; it is pinned now.
    Pinned,
    /// The key already has a valid chain; nothing was written.
    AlreadyEnrolled,
    /// The list has another root (or another root is pinned), so the key cannot be a root; it
    /// needs to be trusted from a machine whose key is.
    OtherRoot { root_key_id: String },
}

/// Lists `key` of `approver` as the root of `approvals_dir`'s chain, signed by itself, at `now`,
/// and pins it, when the chain has no root. Run only for a person's in-app action. Holds the
/// lock and reads both files again after taking it, so concurrent callers enroll one root.
/// Blocks.
pub(crate) fn enroll_root(
    approvals_dir: &Path,
    key: &KeyPair,
    approver: &str,
    now: DateTime<Utc>,
) -> io::Result<Enrollment> {
    let _lock = lock_keys(approvals_dir)?;
    let current = read(approvals_dir)?;
    if current.chain.key(key.key_id()).is_some() {
        if current.chain.root_key_id() == Some(key.key_id()) && current.pin == Pin::None {
            write_pin(approvals_dir, &pin_of(key, now)?)?;
            return Ok(Enrollment::Pinned);
        }
        return Ok(Enrollment::AlreadyEnrolled);
    }
    if let Some(root) = current.chain.root_key_id() {
        return Ok(Enrollment::OtherRoot {
            root_key_id: root.to_string(),
        });
    }
    match &current.pin {
        Pin::Pinned(pin) if pin.root_key_id != key.key_id() => {
            return Ok(Enrollment::OtherRoot {
                root_key_id: pin.root_key_id.clone(),
            });
        }
        Pin::Unreadable => {
            return Ok(Enrollment::OtherRoot {
                root_key_id: String::new(),
            });
        }
        _ => {}
    }
    let root = signed_entry(key, key, approver, now, None)?;
    let mut entries = current.entries;
    entries.insert(0, root.clone());
    write_entries(approvals_dir, &entries)?;
    write_pin(approvals_dir, &pin_of(key, now)?)?;
    Ok(Enrollment::Enrolled(root))
}

/// What re-enrolling the root did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReEnrolled {
    pub root_key_id: String,
    /// The root pinned before, when there was a readable one.
    pub previous: Option<String>,
}

/// Accepts the chain's current root as this machine's pinned root, signing the new pin with
/// `key`, which must be that root. The only way to change a pin. Holds the lock. Blocks.
pub(crate) fn re_enroll_root(
    approvals_dir: &Path,
    key: &KeyPair,
    now: DateTime<Utc>,
) -> io::Result<ReEnrolled> {
    let _lock = lock_keys(approvals_dir)?;
    let current = read(approvals_dir)?;
    match current.chain.root_key_id() {
        Some(root) if root == key.key_id() => {}
        Some(root) => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "the root {root} is not this machine's approval key {}; re-enroll on the machine that holds the root",
                    key.key_id()
                ),
            ));
        }
        None => {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "the trusted approvers have no root to re-enroll; enroll an approval key first",
            ));
        }
    }
    let previous = match &current.pin {
        Pin::Pinned(pin) => Some(pin.root_key_id.clone()),
        _ => None,
    };
    write_pin(approvals_dir, &pin_of(key, now)?)?;
    Ok(ReEnrolled {
        root_key_id: key.key_id().to_string(),
        previous,
    })
}

/// What adding a key did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Added {
    Added(ApproverEntry),
    /// The key already has a valid chain; nothing was written.
    AlreadyTrusted,
}

/// Lists the key `public_key` of `approver` in `approvals_dir`, signed into the chain by
/// `signer`, at `now`. Refused unless `signer` is trusted at `now` under the pinned root. A key
/// listed without a valid chain is listed again, chained. Holds the lock. Blocks.
pub(crate) fn add_signed(
    approvals_dir: &Path,
    signer: &KeyPair,
    approver: &str,
    public_key: &[u8],
    now: DateTime<Utc>,
) -> io::Result<Added> {
    let _lock = lock_keys(approvals_dir)?;
    let current = read(approvals_dir)?;
    require_trusted_signer(&current, signer, now)?;
    let added_id = key_id(public_key);
    if current.chain.key(&added_id).is_some() {
        return Ok(Added::AlreadyTrusted);
    }
    let entry = ApproverEntry {
        approver: approver.to_string(),
        key_id: added_id,
        public_key: public_key.to_vec(),
        added_at: now,
        retired_at: None,
        signed_by: String::new(),
        chain_signature: Vec::new(),
    };
    let entry = sign_entry(signer.pkcs8(), entry).map_err(io::Error::other)?;
    let mut entries = current.entries;
    entries.push(entry.clone());
    write_entries(approvals_dir, &entries)?;
    Ok(Added::Added(entry))
}

/// What retiring a key did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Retired {
    Retired(ApproverEntry),
    /// The key was retired already; nothing was written.
    AlreadyRetired {
        retired_at: DateTime<Utc>,
    },
}

/// Retires the chained key `key_id` in `approvals_dir` at `now` with a retirement entry signed
/// by `signer`, which must be trusted at `now` under the pinned root. The key stays listed. A key
/// with no valid chain is an error, and so is the root unless `signer` is the root. Holds the lock. Blocks.
pub(crate) fn retire_signed(
    approvals_dir: &Path,
    signer: &KeyPair,
    key_id: &str,
    now: DateTime<Utc>,
) -> io::Result<Retired> {
    let _lock = lock_keys(approvals_dir)?;
    let current = read(approvals_dir)?;
    require_trusted_signer(&current, signer, now)?;
    let Some(key) = current.chain.key(key_id) else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("the key {key_id} has no valid chain to the root"),
        ));
    };
    if let Some(retired_at) = key.retired_at {
        return Ok(Retired::AlreadyRetired { retired_at });
    }
    if current.chain.root_key_id() == Some(key_id) && signer.key_id() != key_id {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("only the root key {key_id} can retire itself"),
        ));
    }
    let entry = ApproverEntry {
        approver: key.approver.clone(),
        key_id: key_id.to_string(),
        public_key: key.public_key.clone(),
        added_at: key.added_at,
        retired_at: Some(now),
        signed_by: String::new(),
        chain_signature: Vec::new(),
    };
    let entry = sign_entry(signer.pkcs8(), entry).map_err(io::Error::other)?;
    let mut entries = current.entries;
    entries.push(entry.clone());
    write_entries(approvals_dir, &entries)?;
    Ok(Retired::Retired(entry))
}

/// Replaces the entries of `approvals_dir` as given, under the lock: for tests that write lists
/// no person action would.
#[cfg(test)]
pub(crate) fn replace_entries(approvals_dir: &Path, entries: &[ApproverEntry]) -> io::Result<()> {
    let _lock = lock_keys(approvals_dir)?;
    write_entries(approvals_dir, entries)
}

fn require_trusted_signer(
    current: &FileApprovers,
    signer: &KeyPair,
    now: DateTime<Utc>,
) -> io::Result<()> {
    if current.root_changed() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the trusted approvers' root is not the pinned root; re-enroll the root first",
        ));
    }
    if !current.chain.trusts_at(signer.key_id(), now) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "this machine's approval key {} is not trusted; enroll it first",
                signer.key_id()
            ),
        ));
    }
    Ok(())
}

/// An entry for `key` of `approver`, signed by `signer`.
fn signed_entry(
    signer: &KeyPair,
    key: &KeyPair,
    approver: &str,
    added_at: DateTime<Utc>,
    retired_at: Option<DateTime<Utc>>,
) -> io::Result<ApproverEntry> {
    let entry = ApproverEntry {
        approver: approver.to_string(),
        key_id: key.key_id().to_string(),
        public_key: key.public_key().to_vec(),
        added_at,
        retired_at,
        signed_by: String::new(),
        chain_signature: Vec::new(),
    };
    sign_entry(signer.pkcs8(), entry).map_err(io::Error::other)
}

fn pin_of(key: &KeyPair, now: DateTime<Utc>) -> io::Result<RootPin> {
    RootPin::sign(key.pkcs8(), now).map_err(io::Error::other)
}

/// Reads both files; the caller holds the lock.
fn read(approvals_dir: &Path) -> io::Result<FileApprovers> {
    let entries = read_entries(approvals_dir)?;
    let pin = read_pin(approvals_dir)?;
    Ok(FileApprovers::new(entries, pin))
}

/// Reads a file, `None` when missing; one that is not text is renamed aside and `None`.
fn read_text(path: &Path) -> io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            set_aside(path, &error.to_string())?;
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Reads the entries; the caller holds the lock.
fn read_entries(approvals_dir: &Path) -> io::Result<Vec<ApproverEntry>> {
    let path = approvers_path(approvals_dir);
    let Some(text) = read_text(&path)? else {
        return Ok(Vec::new());
    };
    match toml::from_str::<ApproversFile>(&text) {
        Ok(file) => Ok(file.key.into_iter().map(ApproverEntry::from).collect()),
        Err(error) => {
            set_aside(&path, &error.to_string())?;
            Ok(Vec::new())
        }
    }
}

/// Reads the pin; the caller holds the lock.
fn read_pin(approvals_dir: &Path) -> io::Result<Pin> {
    let path = root_pin_path(approvals_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Pin::None),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            set_aside(&path, &error.to_string())?;
            return Ok(Pin::Unreadable);
        }
        Err(error) => return Err(error),
    };
    match toml::from_str::<PinRecord>(&text) {
        Ok(record) => Ok(Pin::Pinned(RootPin {
            root_key_id: record.root_key_id,
            public_key: record.public_key,
            pinned_at: record.pinned_at,
            signature: record.signature,
        })),
        Err(error) => {
            // Kept in place, so the root stays refused until the person re-enrolls.
            log::error!(
                "approvals: {} cannot be read; no root matches it until the root is re-enrolled: {error}",
                path.display()
            );
            Ok(Pin::Unreadable)
        }
    }
}

/// Writes the entries atomically; the caller holds the lock.
fn write_entries(approvals_dir: &Path, entries: &[ApproverEntry]) -> io::Result<()> {
    let file = ApproversFile {
        key: entries.iter().map(EntryRecord::from).collect(),
    };
    let text = toml::to_string(&file).map_err(io::Error::other)?;
    write_atomically(&approvers_path(approvals_dir), text.as_bytes())
}

/// Writes the pin atomically; the caller holds the lock.
fn write_pin(approvals_dir: &Path, pin: &RootPin) -> io::Result<()> {
    let record = PinRecord {
        root_key_id: pin.root_key_id.clone(),
        public_key: pin.public_key.clone(),
        pinned_at: pin.pinned_at,
        signature: pin.signature.clone(),
    };
    let text = toml::to_string(&record).map_err(io::Error::other)?;
    write_atomically(&root_pin_path(approvals_dir), text.as_bytes())
}

/// Renames the corrupt file at `path` to the first free `<name>.corrupt-<n>` and logs it.
fn set_aside(path: &Path, reason: &str) -> io::Result<PathBuf> {
    let mut n = 1u32;
    let aside = loop {
        let mut name = path.as_os_str().to_os_string();
        name.push(format!(".corrupt-{n}"));
        let candidate = PathBuf::from(name);
        if !candidate.exists() {
            break candidate;
        }
        n += 1;
    };
    std::fs::rename(path, &aside)?;
    log::error!(
        "approvals: {} is corrupt and was moved to {}; reading no trusted approvers: {reason}",
        path.display(),
        aside.display()
    );
    Ok(aside)
}
