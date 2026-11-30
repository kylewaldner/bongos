//! The trusted approvers file, `approvers.toml` in the approvals directory.
//!
//! Each `[[key]]` entry lists one approval key: who it belongs to, its key id and base64 public
//! key, when it was added and (once retired) when it was retired, and the key id and signature
//! that chain it to the root. Keys are never removed: retiring a key sets its `retired_at` and
//! it stays listed. The first entry is the root.
//!
//! Every change rewrites the file atomically while holding the approvals directory's lock. A
//! file that cannot be parsed is renamed aside to `approvers.toml.corrupt-<n>` (the lowest unused
//! `n`), logged, and read as an empty list.

use std::io;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use bongos_approvals_model::{KeyLookup, TrustedApprovers, key_id};
use chrono::{DateTime, SecondsFormat, Utc};
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};

use crate::{lock_keys, write_atomically};

/// The name of the trusted approvers file in the approvals directory.
pub const APPROVERS_FILE: &str = "approvers.toml";

/// One listed approval key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApproverEntry {
    pub approver: String,
    pub key_id: String,
    #[serde(with = "base64_bytes")]
    pub public_key: Vec<u8>,
    pub added_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_at: Option<DateTime<Utc>>,
    /// The key id of the key that signed this entry into the chain.
    pub signed_by: String,
    #[serde(with = "base64_bytes")]
    pub chain_signature: Vec<u8>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ApproversFile {
    #[serde(default)]
    key: Vec<ApproverEntry>,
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

/// The trusted approvers listed in one approvals directory, as read at one time.
///
/// For now an entry is trusted when it is listed and its key id is the digest of its public key;
/// the chain fields are read, written and fingerprinted, and checking the chain to the root comes
/// later. A listed entry whose key id does not match its public key has
/// [`KeyLookup::NoValidChain`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileApprovers {
    entries: Vec<ApproverEntry>,
}

impl FileApprovers {
    /// Reads the list in `approvals_dir`, holding its lock; a missing file is an empty list and a
    /// corrupt one is renamed aside. Blocks, so call it off the main thread.
    pub fn load(approvals_dir: &Path) -> io::Result<Self> {
        let _lock = lock_keys(approvals_dir)?;
        Ok(Self {
            entries: read_entries(approvals_dir)?,
        })
    }

    pub fn entries(&self) -> &[ApproverEntry] {
        &self.entries
    }

    /// Lists `entry` in `approvals_dir` after the existing entries. An entry with a key id that
    /// is already listed is refused. Blocks.
    pub fn add(approvals_dir: &Path, entry: ApproverEntry) -> io::Result<Self> {
        update(approvals_dir, |entries| {
            if entries.iter().any(|listed| listed.key_id == entry.key_id) {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("the key {} is already listed", entry.key_id),
                ));
            }
            entries.push(entry);
            Ok(())
        })
    }

    /// Marks the key `key_id` in `approvals_dir` retired at `now`; it stays listed. Retiring an
    /// already retired key keeps its first `retired_at`. An unlisted key is an error. Blocks.
    pub fn retire(approvals_dir: &Path, key_id: &str, now: DateTime<Utc>) -> io::Result<Self> {
        update(approvals_dir, |entries| {
            let entry = entries
                .iter_mut()
                .find(|entry| entry.key_id == key_id)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("the key {key_id} is not listed"),
                    )
                })?;
            entry.retired_at.get_or_insert(now);
            Ok(())
        })
    }
}

impl TrustedApprovers for FileApprovers {
    fn lookup(&self, id: &str, _at: DateTime<Utc>) -> KeyLookup {
        let Some(entry) = self.entries.iter().find(|entry| entry.key_id == id) else {
            return KeyLookup::Unknown;
        };
        if key_id(&entry.public_key) != entry.key_id {
            return KeyLookup::NoValidChain;
        }
        match entry.retired_at {
            Some(retired_at) => KeyLookup::Retired {
                approver: entry.approver.clone(),
                public_key: entry.public_key.clone(),
                retired_at,
            },
            None => KeyLookup::Trusted {
                approver: entry.approver.clone(),
                public_key: entry.public_key.clone(),
            },
        }
    }

    /// The hex SHA-256 of one line per entry, in file order. A line is the entry's fields
    /// separated by single spaces and ended by `\n`: the approver (Rust `escape_default`), the
    /// key id, the public key in base64, `added_at` and `retired_at` in RFC 3339 UTC with `Z`
    /// (`retired_at` empty when unset), `signed_by` (`escape_default`) and the chain signature
    /// in base64.
    fn fingerprint(&self) -> String {
        let mut text = String::new();
        for entry in &self.entries {
            let retired = entry
                .retired_at
                .map(|at| at.to_rfc3339_opts(SecondsFormat::AutoSi, true))
                .unwrap_or_default();
            text.push_str(&format!(
                "{} {} {} {} {retired} {} {}\n",
                entry.approver.escape_default(),
                entry.key_id.escape_default(),
                BASE64.encode(&entry.public_key),
                entry.added_at.to_rfc3339_opts(SecondsFormat::AutoSi, true),
                entry.signed_by.escape_default(),
                BASE64.encode(&entry.chain_signature),
            ));
        }
        digest(&SHA256, text.as_bytes())
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn root_key_id(&self) -> Option<String> {
        self.entries.first().map(|entry| entry.key_id.clone())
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

/// Applies `change` to the list under the lock and writes it back atomically.
fn update(
    approvals_dir: &Path,
    change: impl FnOnce(&mut Vec<ApproverEntry>) -> io::Result<()>,
) -> io::Result<FileApprovers> {
    let _lock = lock_keys(approvals_dir)?;
    let mut entries = read_entries(approvals_dir)?;
    change(&mut entries)?;
    let file = ApproversFile { key: entries };
    let text = toml::to_string(&file).map_err(io::Error::other)?;
    write_atomically(&approvers_path(approvals_dir), text.as_bytes())?;
    Ok(FileApprovers { entries: file.key })
}

/// Reads the entries; the caller holds the lock.
fn read_entries(approvals_dir: &Path) -> io::Result<Vec<ApproverEntry>> {
    let path = approvers_path(approvals_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            set_aside(&path, &error.to_string())?;
            return Ok(Vec::new());
        }
        Err(error) => return Err(error),
    };
    match toml::from_str::<ApproversFile>(&text) {
        Ok(file) => Ok(file.key),
        Err(error) => {
            set_aside(&path, &error.to_string())?;
            Ok(Vec::new())
        }
    }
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
