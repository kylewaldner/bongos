//! The signed chain of trusted approval keys.
//!
//! The trusted approvers are a list of [`ApproverEntry`]s. The first entry is the root: it is
//! signed by its own key. Every later entry is signed by a key that an earlier entry already
//! trusts and that was not retired at the entry's time. An entry with `retired_at` set is a
//! retirement of a key listed before it; it counts only when a trusted key signed it. An entry
//! that is not chained this way trusts nothing: an appended plain line, an entry signed by an
//! unknown key, a tampered entry, and a second self-signed root are all ignored.
//!
//! [`verify_chain`] walks the list once and returns the [`Chain`] of trusted keys. The root is
//! pinned with a signed [`RootPin`]; trusted approvers whose root differs from the pin verify
//! nothing.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, SecondsFormat, Utc};
use ring::digest::{SHA256, digest};
use ring::signature::{ED25519, KeyPair as _, UnparsedPublicKey};

use crate::keys::{hex, key_id, key_pair};
use crate::{KeyLookup, SignError};

/// The domain tag of an entry's signing bytes; it versions the format.
const ENTRY_TAG: &str = "bongos-approver-entry/1";

/// The domain tag of a root pin's signing bytes.
const PIN_TAG: &str = "bongos-approver-root/1";

/// The domain tag of the fingerprint's input.
const FINGERPRINT_TAG: &str = "bongos-approvers-fingerprint/1";

/// One entry of the trusted approvers: a key added to the chain, or (with `retired_at`) the
/// retirement of a key listed before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApproverEntry {
    pub approver: String,
    pub key_id: String,
    pub public_key: Vec<u8>,
    pub added_at: DateTime<Utc>,
    pub retired_at: Option<DateTime<Utc>>,
    /// The key id of the key that signed this entry into the chain; the entry's own key id for
    /// the root.
    pub signed_by: String,
    /// The Ed25519 signature of `signed_by` over [`ApproverEntry::signing_bytes`].
    pub chain_signature: Vec<u8>,
}

/// Appends `value` with its length as a big-endian `u64` in front.
fn push_field(out: &mut Vec<u8>, value: &[u8]) {
    out.extend_from_slice(&(value.len() as u64).to_be_bytes());
    out.extend_from_slice(value);
}

fn time_text(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

/// `-` when unset, `+<RFC 3339 UTC>` when set.
fn optional_time_text(at: Option<DateTime<Utc>>) -> String {
    match at {
        None => "-".to_string(),
        Some(at) => format!("+{}", time_text(at)),
    }
}

impl ApproverEntry {
    /// The bytes that are signed: the domain tag `bongos-approver-entry/1`, then the approver,
    /// key id, public key, `added_at`, `retired_at` (`-` when unset, `+<time>` when set) and
    /// `signed_by`, each preceded by its length in bytes as a big-endian `u64`. Times are RFC 3339
    /// in UTC. No value can run into the next.
    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        push_field(&mut out, ENTRY_TAG.as_bytes());
        push_field(&mut out, self.approver.as_bytes());
        push_field(&mut out, self.key_id.as_bytes());
        push_field(&mut out, &self.public_key);
        push_field(&mut out, time_text(self.added_at).as_bytes());
        push_field(&mut out, optional_time_text(self.retired_at).as_bytes());
        push_field(&mut out, self.signed_by.as_bytes());
        out
    }

    /// Whether this entry claims to be a root: an addition signed by its own key.
    pub fn claims_root(&self) -> bool {
        self.retired_at.is_none() && self.signed_by == self.key_id
    }

    /// Whether `public_key` signed this entry.
    fn signed_with(&self, public_key: &[u8]) -> bool {
        UnparsedPublicKey::new(&ED25519, public_key)
            .verify(&self.signing_bytes(), &self.chain_signature)
            .is_ok()
    }
}

/// Signs `entry` into the chain with the PKCS#8 Ed25519 key `signer_pkcs8`: sets `signed_by` to
/// the signer's key id and `chain_signature` to its signature.
pub fn sign_entry(
    signer_pkcs8: &[u8],
    mut entry: ApproverEntry,
) -> Result<ApproverEntry, SignError> {
    let pair = key_pair(signer_pkcs8)?;
    entry.signed_by = key_id(pair.public_key().as_ref());
    entry.chain_signature = pair.sign(&entry.signing_bytes()).as_ref().to_vec();
    Ok(entry)
}

/// A key with a valid chain to the root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainedKey {
    pub approver: String,
    pub public_key: Vec<u8>,
    pub added_at: DateTime<Utc>,
    /// The earliest valid retirement, when there is one.
    pub retired_at: Option<DateTime<Utc>>,
}

/// The keys of a list of entries that have a valid chain to its root.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chain {
    root: Option<String>,
    trusted: BTreeMap<String, ChainedKey>,
    listed: BTreeSet<String>,
}

impl Chain {
    /// The root's key id, when the first entry is a valid self-signed root.
    pub fn root_key_id(&self) -> Option<&str> {
        self.root.as_deref()
    }

    /// The chained key `key_id`, when it has a valid chain.
    pub fn key(&self, key_id: &str) -> Option<&ChainedKey> {
        self.trusted.get(key_id)
    }

    /// Whether `key_id` is chained and not retired at `at`.
    pub fn trusts_at(&self, key_id: &str, at: DateTime<Utc>) -> bool {
        self.trusted
            .get(key_id)
            .is_some_and(|key| key.retired_at.is_none_or(|retired_at| retired_at > at))
    }

    /// What is known about `key_id`: chained keys are trusted or retired, listed keys without a
    /// valid chain have [`KeyLookup::NoValidChain`], others are [`KeyLookup::Unknown`].
    pub fn lookup(&self, key_id: &str) -> KeyLookup {
        match self.trusted.get(key_id) {
            Some(key) => match key.retired_at {
                Some(retired_at) => KeyLookup::Retired {
                    approver: key.approver.clone(),
                    public_key: key.public_key.clone(),
                    retired_at,
                },
                None => KeyLookup::Trusted {
                    approver: key.approver.clone(),
                    public_key: key.public_key.clone(),
                },
            },
            None if self.listed.contains(key_id) => KeyLookup::NoValidChain,
            None => KeyLookup::Unknown,
        }
    }
}

/// Walks `entries` in order and returns the keys with a valid chain to the root.
///
/// The first entry is the root when its key id is its public key's, it is not a retirement, it
/// names itself as `signed_by` and its own key signed it; otherwise nothing is trusted. Every
/// later entry counts only when its key id is its public key's and `signed_by` names a key
/// already chained by an earlier entry, not retired by an earlier entry of the list, added no
/// later than the entry's time and not retired at it (`retired_at` for a retirement, `added_at`
/// otherwise), whose signature over the entry is valid. A later self-signed addition is a second
/// root and is refused. A retirement must match the key's listed approver and public key; the
/// earliest valid one counts. Only the root signs the root's retirement. A second addition of a
/// key already chained changes nothing.
///
/// Entry times are what the signer wrote, so the list order is what stops a retired key: once its
/// retirement is listed, it signs nothing after it, whatever time it claims. The entries are not
/// hash-chained, so a key that is still trusted can sign an entry with any time, and the file can
/// be cut back to an earlier valid list; the root pin and the fingerprint recorded with each
/// approval are what notice that.
pub fn verify_chain(entries: &[ApproverEntry]) -> Chain {
    let mut chain = Chain::default();
    // Keys whose valid retirement is listed above the entry being read.
    let mut retired_above = BTreeSet::new();
    for (index, entry) in entries.iter().enumerate() {
        chain.listed.insert(entry.key_id.clone());
        if key_id(&entry.public_key) != entry.key_id {
            continue;
        }
        if index == 0 {
            if entry.claims_root() && entry.signed_with(&entry.public_key) {
                chain.root = Some(entry.key_id.clone());
                chain.trusted.insert(
                    entry.key_id.clone(),
                    ChainedKey {
                        approver: entry.approver.clone(),
                        public_key: entry.public_key.clone(),
                        added_at: entry.added_at,
                        retired_at: None,
                    },
                );
            }
            continue;
        }
        if chain.root.is_none() || entry.claims_root() {
            continue;
        }
        let at = entry.retired_at.unwrap_or(entry.added_at);
        if retired_above.contains(&entry.signed_by) || !chain.trusts_at(&entry.signed_by, at) {
            continue;
        }
        let signer = &chain.trusted[&entry.signed_by];
        if at < signer.added_at || !entry.signed_with(&signer.public_key) {
            continue;
        }
        if entry.retired_at.is_some()
            && chain.root.as_deref() == Some(entry.key_id.as_str())
            && entry.signed_by != entry.key_id
        {
            continue;
        }
        match entry.retired_at {
            None => {
                chain
                    .trusted
                    .entry(entry.key_id.clone())
                    .or_insert_with(|| ChainedKey {
                        approver: entry.approver.clone(),
                        public_key: entry.public_key.clone(),
                        added_at: entry.added_at,
                        retired_at: None,
                    });
            }
            Some(retired_at) => {
                if let Some(key) = chain.trusted.get_mut(&entry.key_id)
                    && key.approver == entry.approver
                    && key.public_key == entry.public_key
                {
                    retired_above.insert(entry.key_id.clone());
                    key.retired_at = Some(match key.retired_at {
                        Some(earlier) => earlier.min(retired_at),
                        None => retired_at,
                    });
                }
            }
        }
    }
    chain
}

/// The hex SHA-256 of `entries` in order: a domain tag and the entry count, then each entry's
/// approver, key id, public key, `added_at`, `retired_at`, `signed_by` and chain signature, every
/// value preceded by its length, so two different lists never share the input.
pub fn fingerprint_entries(entries: &[ApproverEntry]) -> String {
    let mut out = Vec::new();
    push_field(&mut out, FINGERPRINT_TAG.as_bytes());
    push_field(&mut out, entries.len().to_string().as_bytes());
    for entry in entries {
        push_field(&mut out, entry.approver.as_bytes());
        push_field(&mut out, entry.key_id.as_bytes());
        push_field(&mut out, &entry.public_key);
        push_field(&mut out, time_text(entry.added_at).as_bytes());
        push_field(&mut out, optional_time_text(entry.retired_at).as_bytes());
        push_field(&mut out, entry.signed_by.as_bytes());
        push_field(&mut out, &entry.chain_signature);
    }
    hex(digest(&SHA256, &out).as_ref())
}

/// The root key this machine accepted, signed by that key when it was enrolled or re-enrolled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootPin {
    pub root_key_id: String,
    pub public_key: Vec<u8>,
    pub pinned_at: DateTime<Utc>,
    pub signature: Vec<u8>,
}

impl RootPin {
    /// The tag `bongos-approver-root/1`, the root's key id, its public key and `pinned_at`, each
    /// preceded by its length.
    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        push_field(&mut out, PIN_TAG.as_bytes());
        push_field(&mut out, self.root_key_id.as_bytes());
        push_field(&mut out, &self.public_key);
        push_field(&mut out, time_text(self.pinned_at).as_bytes());
        out
    }

    /// A pin of the key `root_pkcs8`, signed by it.
    pub fn sign(root_pkcs8: &[u8], pinned_at: DateTime<Utc>) -> Result<Self, SignError> {
        let pair = key_pair(root_pkcs8)?;
        let public_key = pair.public_key().as_ref().to_vec();
        let mut pin = RootPin {
            root_key_id: key_id(&public_key),
            public_key,
            pinned_at,
            signature: Vec::new(),
        };
        pin.signature = pair.sign(&pin.signing_bytes()).as_ref().to_vec();
        Ok(pin)
    }

    /// Whether the pin names its own public key and that key signed it.
    pub fn is_valid(&self) -> bool {
        key_id(&self.public_key) == self.root_key_id
            && UnparsedPublicKey::new(&ED25519, &self.public_key)
                .verify(&self.signing_bytes(), &self.signature)
                .is_ok()
    }
}
