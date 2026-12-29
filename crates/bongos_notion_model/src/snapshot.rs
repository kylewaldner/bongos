//! The snapshot of a pulled page: the sidecar `.<name>.md.notion.toml` beside a markdown note.
//!
//! The sidecar records which page the note came from, the hash of the markdown file as bongos last
//! wrote or pushed it, and one entry per block with the markdown it rendered to and a hash of the
//! block's stable fields. Unknown keys, at the top level and inside each block, survive a read and
//! a write. Nothing here holds a token.
//!
//! A pull writes the new snapshot to `<sidecar>.pending` first, then the markdown, then renames the
//! pending file over the sidecar ([`promote`]). [`recover`] finishes or undoes an interrupted pull.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use bongos_core::fs::{FileMode, WriteOptions, write_atomic_with_options};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::types::Block;

/// The sidecar format this module writes.
pub const SCHEMA: i64 = 1;

/// Why a sidecar could not be read or written. Every case names the file.
#[derive(Debug, Error)]
pub enum SnapshotError {
    #[error("cannot read {}: {source}", path.display())]
    Read { path: PathBuf, source: io::Error },
    #[error("cannot parse {}: {source}", path.display())]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("cannot serialize the snapshot for {}: {source}", path.display())]
    Serialize {
        path: PathBuf,
        source: toml::ser::Error,
    },
    #[error("cannot write {}: {source}", path.display())]
    Write { path: PathBuf, source: io::Error },
}

/// The contents of a sidecar.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub schema: i64,
    /// The page's url. Other readers of the sidecar look only at this key.
    pub url: String,
    pub page_id: String,
    #[serde(default)]
    pub title: String,
    /// When the pull ran; for display only.
    #[serde(default)]
    pub pulled_at: String,
    /// The page's last edited time at the pull; for display only.
    #[serde(default)]
    pub page_edited: String,
    /// [`local_hash`] of the markdown file as bongos last wrote or pushed it.
    pub local_hash: String,
    /// Keys this version does not name, kept as they were.
    #[serde(flatten)]
    pub extra: toml::Table,
    #[serde(rename = "block", default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<SnapshotBlock>,
}

/// One block of a snapshot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SnapshotBlock {
    pub id: String,
    /// The parent block's id; empty for a block directly on the page.
    #[serde(default)]
    pub parent: String,
    pub kind: String,
    #[serde(default)]
    pub markdown: String,
    /// [`block_hash`] of the block at the pull.
    pub hash: String,
    #[serde(default)]
    pub lossy: bool,
    #[serde(default)]
    pub opaque: bool,
    /// Keys this version does not name, kept as they were.
    #[serde(flatten)]
    pub extra: toml::Table,
}

impl Snapshot {
    /// A snapshot with no blocks and no extra keys.
    pub fn new(url: impl Into<String>, page_id: impl Into<String>) -> Snapshot {
        Snapshot {
            schema: SCHEMA,
            url: url.into(),
            page_id: page_id.into(),
            title: String::new(),
            pulled_at: String::new(),
            page_edited: String::new(),
            local_hash: String::new(),
            extra: toml::Table::new(),
            blocks: Vec::new(),
        }
    }

    pub fn parse(text: &str) -> Result<Snapshot, toml::de::Error> {
        toml::from_str(text)
    }

    pub fn to_toml_string(&self) -> Result<String, toml::ser::Error> {
        toml::to_string(self)
    }

    /// Reads the sidecar at `path`. An unreadable or unparsable file is an error naming `path`.
    pub fn read(path: &Path) -> Result<Snapshot, SnapshotError> {
        let text = fs::read_to_string(path).map_err(|source| SnapshotError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Snapshot::parse(&text).map_err(|source| SnapshotError::Parse {
            path: path.to_path_buf(),
            source,
        })
    }

    /// Replaces the file at `path` with this snapshot, atomically.
    pub fn write(&self, path: &Path) -> Result<(), SnapshotError> {
        let text = self
            .to_toml_string()
            .map_err(|source| SnapshotError::Serialize {
                path: path.to_path_buf(),
                source,
            })?;
        write_atomic_with_options(
            path,
            text.as_bytes(),
            WriteOptions {
                mode: FileMode::KeepOrUmask,
            },
        )
        .map_err(|source| SnapshotError::Write {
            path: path.to_path_buf(),
            source,
        })
    }
}

/// `sha256:<hex>` of `bytes`.
fn sha256(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

/// The hash of a markdown file's bytes, as recorded in [`Snapshot::local_hash`].
pub fn local_hash(markdown: impl AsRef<[u8]>) -> String {
    sha256(markdown.as_ref())
}

/// Whether the markdown `markdown` differs from the file the snapshot was taken against.
pub fn has_local_edits(markdown: impl AsRef<[u8]>, snapshot: &Snapshot) -> bool {
    local_hash(markdown) != snapshot.local_hash
}

/// The hash of a block's stable fields: its type and its type object, without the parts Notion
/// changes on every fetch (a hosted file's signed `url` and its `expiry_time`).
pub fn block_hash(block: &Block) -> String {
    let type_str = block
        .raw
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_else(|| block.kind.as_type_str());
    stable_hash(type_str, block.raw.get(type_str).unwrap_or(&Value::Null))
}

/// [`block_hash`] from the type string and the type object. Key order never changes the hash.
pub fn stable_hash(type_str: &str, type_object: &Value) -> String {
    let mut stable = type_object.clone();
    if let Some(object) = stable.as_object_mut() {
        object.remove("expiry_time");
        if let Some(file) = object.get_mut("file").and_then(Value::as_object_mut) {
            file.remove("url");
            file.remove("expiry_time");
        }
    }
    let mut text = String::new();
    text.push_str(type_str);
    text.push('\n');
    write_canonical(&stable, &mut text);
    sha256(text.as_bytes())
}

/// JSON with object keys sorted, whatever order the map keeps them in.
fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(object) => {
            let mut keys: Vec<&String> = object.keys().collect();
            keys.sort();
            out.push('{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                write_canonical(&object[key.as_str()], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

/// The sidecar of the markdown note at `markdown`: `.<name>.notion.toml` in the same folder.
pub fn sidecar_path(markdown: &Path) -> PathBuf {
    let name = markdown
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    markdown.with_file_name(format!(".{name}.notion.toml"))
}

/// Where a pull stages the new snapshot: `<sidecar>.pending`.
pub fn pending_path(sidecar: &Path) -> PathBuf {
    let mut name = sidecar.file_name().unwrap_or_default().to_os_string();
    name.push(".pending");
    sidecar.with_file_name(name)
}

/// The marker a first pull leaves while it creates the note: the sidecar's name with
/// `.notion.creating` in place of `.notion.toml`.
pub fn creating_path(sidecar: &Path) -> PathBuf {
    let name = sidecar
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = name.strip_suffix(".toml").unwrap_or(&name);
    sidecar.with_file_name(format!("{stem}.creating"))
}

/// Writes `snapshot` to [`pending_path`] of `sidecar`, atomically, and returns that path.
pub fn write_pending(sidecar: &Path, snapshot: &Snapshot) -> Result<PathBuf, SnapshotError> {
    let pending = pending_path(sidecar);
    snapshot.write(&pending)?;
    Ok(pending)
}

/// Renames the pending snapshot over the sidecar.
pub fn promote(sidecar: &Path) -> io::Result<()> {
    fs::rename(pending_path(sidecar), sidecar)
}

/// The files of one pulled note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotPaths {
    pub markdown: PathBuf,
    pub sidecar: PathBuf,
    pub pending: PathBuf,
    pub creating: PathBuf,
}

impl SnapshotPaths {
    /// The sidecar, pending file and marker of the markdown note at `markdown`.
    pub fn for_note(markdown: &Path) -> SnapshotPaths {
        let sidecar = sidecar_path(markdown);
        SnapshotPaths {
            markdown: markdown.to_path_buf(),
            pending: pending_path(&sidecar),
            creating: creating_path(&sidecar),
            sidecar,
        }
    }
}

/// What [`recover`] did. All false: nothing needed doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Recovery {
    /// The pending snapshot matched the markdown and replaced the sidecar.
    pub promoted: bool,
    /// The pending snapshot did not match the markdown (or could not be read) and was deleted.
    pub pending_discarded: bool,
    /// A creating marker beside a sidecar was deleted.
    pub marker_deleted: bool,
}

impl Recovery {
    pub fn is_nothing(&self) -> bool {
        *self == Recovery::default()
    }
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, SnapshotError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(SnapshotError::Read {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn remove(path: &Path) -> Result<(), SnapshotError> {
    fs::remove_file(path).map_err(|source| SnapshotError::Write {
        path: path.to_path_buf(),
        source,
    })
}

/// Finishes or undoes an interrupted pull of one note, so at most one of the sidecar and the
/// pending snapshot is left:
///
/// - A sidecar that cannot be read or parsed is an error naming it; nothing is changed.
/// - A pending snapshot whose `local_hash` matches the markdown file's bytes is renamed over the
///   sidecar. One that does not match, cannot be parsed, or whose markdown is missing is deleted,
///   and the old sidecar (if any) still describes the markdown.
/// - With a sidecar in place, a leftover creating marker is deleted; without one it is kept.
pub fn recover(paths: &SnapshotPaths) -> Result<Recovery, SnapshotError> {
    let mut recovery = Recovery::default();
    let mut has_sidecar = false;
    if let Some(bytes) = read_optional(&paths.sidecar)? {
        let text = String::from_utf8_lossy(&bytes);
        Snapshot::parse(&text).map_err(|source| SnapshotError::Parse {
            path: paths.sidecar.clone(),
            source,
        })?;
        has_sidecar = true;
    }
    let pending = match fs::read(&paths.pending) {
        Ok(bytes) => Some(Snapshot::parse(&String::from_utf8_lossy(&bytes)).ok()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(_) => Some(None),
    };
    if let Some(pending) = pending {
        let markdown = read_optional(&paths.markdown)?;
        let matches = match (&pending, &markdown) {
            (Some(pending), Some(markdown)) => !has_local_edits(markdown, pending),
            _ => false,
        };
        if matches {
            fs::rename(&paths.pending, &paths.sidecar).map_err(|source| SnapshotError::Write {
                path: paths.sidecar.clone(),
                source,
            })?;
            recovery.promoted = true;
            has_sidecar = true;
        } else {
            remove(&paths.pending)?;
            recovery.pending_discarded = true;
        }
    }
    if has_sidecar && paths.creating.exists() {
        remove(&paths.creating)?;
        recovery.marker_deleted = true;
    }
    Ok(recovery)
}
