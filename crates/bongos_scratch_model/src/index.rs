use std::collections::BTreeMap;
use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::note::NoteId;

const INDEX_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortKey {
    Created,
    #[default]
    Modified,
    Opened,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SortChoice {
    pub by: SortKey,
    pub reversed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexEntry {
    pub created: DateTime<Utc>,
    pub modified: DateTime<Utc>,
    pub opened: Option<DateTime<Utc>>,
    /// Cached preview; empty when the note has no title.
    pub title: String,
    pub len: u64,
    pub mtime: DateTime<Utc>,
    pub digest: String,
    /// The note's name; absent in indexes written before notes had names, and filled in the
    /// next time the store opens or reconciles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Index {
    pub version: u32,
    #[serde(default)]
    pub sort: SortChoice,
    pub notes: BTreeMap<NoteId, IndexEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Damaged {
    pub reason: String,
}

impl fmt::Display for Damaged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "damaged scratch index: {}", self.reason)
    }
}

impl std::error::Error for Damaged {}

impl Default for Index {
    fn default() -> Self {
        Index {
            version: INDEX_VERSION,
            sort: SortChoice::default(),
            notes: BTreeMap::new(),
        }
    }
}

impl Index {
    pub fn parse(bytes: &[u8]) -> Result<Index, Damaged> {
        let index: Index = serde_json::from_slice(bytes).map_err(|error| Damaged {
            reason: error.to_string(),
        })?;
        if index.version != INDEX_VERSION {
            return Err(Damaged {
                reason: format!("unsupported version {}", index.version),
            });
        }
        Ok(index)
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        // Serializing plain structs, strings and a BTreeMap cannot fail.
        let mut bytes = serde_json::to_vec_pretty(self).unwrap_or_default();
        bytes.push(b'\n');
        bytes
    }
}

/// What the index remembers about a note file, to tell whether it changed on disk.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Fingerprint {
    pub len: u64,
    pub mtime: DateTime<Utc>,
    pub digest: String,
}

impl Fingerprint {
    pub fn of(bytes: &[u8], mtime: DateTime<Utc>) -> Fingerprint {
        let digest = Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Fingerprint {
            len: bytes.len() as u64,
            mtime,
            digest,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(h: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 3, 4, h, 0, 0).unwrap()
    }

    #[test]
    fn index_round_trip() {
        let print = Fingerprint::of(b"# hello\n", at(3));
        assert_eq!(print.len, 8);
        assert_eq!(print.digest.len(), 64);
        let mut index = Index {
            sort: SortChoice {
                by: SortKey::Opened,
                reversed: true,
            },
            ..Index::default()
        };
        for (id, opened, name) in [
            ("20260304-010000-abcdef", Some(at(4)), Some("plan")),
            ("loose", None, None),
        ] {
            index.notes.insert(
                NoteId::parse(id).unwrap(),
                IndexEntry {
                    created: at(1),
                    modified: at(2),
                    opened,
                    title: "hello".to_string(),
                    len: print.len,
                    mtime: print.mtime,
                    digest: print.digest.clone(),
                    name: name.map(str::to_string),
                },
            );
        }
        let bytes = index.to_bytes();
        assert_eq!(Index::parse(&bytes), Ok(index.clone()));
        assert_eq!(index.to_bytes(), bytes);
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["version"], 1);
        assert_eq!(value["sort"]["by"], "opened");
        assert_eq!(value["sort"]["reversed"], true);
        let entry = &value["notes"]["20260304-010000-abcdef"];
        assert_eq!(entry["created"], "2026-03-04T01:00:00Z");
        assert_eq!(entry["opened"], "2026-03-04T04:00:00Z");
        assert_eq!(entry["name"], "plan");
        assert!(value["notes"]["loose"]["opened"].is_null());
        assert!(value["notes"]["loose"].get("name").is_none());
    }

    #[test]
    fn bad_json_and_version_2_are_damaged() {
        assert!(Index::parse(b"{not json").is_err());
        assert!(Index::parse(br#"{"version":"1","notes":{}}"#).is_err());
        let damaged = Index::parse(br#"{"version":2,"notes":{}}"#).unwrap_err();
        assert!(damaged.reason.contains('2'));
    }

    #[test]
    fn index_without_sort_reads_modified_newest_first() {
        let index = Index::parse(br#"{"version":1,"notes":{}}"#).unwrap();
        assert_eq!(
            index.sort,
            SortChoice {
                by: SortKey::Modified,
                reversed: false,
            }
        );
        assert!(index.notes.is_empty());
    }
}
