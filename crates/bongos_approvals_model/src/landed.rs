use ring::digest::{SHA256, digest};

use crate::keys::hex;
use crate::statement::{decode, encode};

/// The approval a landing recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LandedApproval {
    /// People's signed approval lines.
    Person { rows: Vec<String> },
    /// A signed grant line and the approval row written from it.
    Grant { grant: String, row: String },
    /// An automatic approval's line.
    Automatic { line: String },
    /// Approvals claimed by `names` with no signature.
    Unsigned { names: Vec<String> },
}

/// The approval evidence recorded with a landing: the approval, and the trusted approvers it was
/// checked against.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LandedEvidence {
    pub approval: Option<LandedApproval>,
    /// See [`fingerprint_of`].
    pub approvers_fingerprint: String,
    pub root_key_id: String,
}

/// The SHA-256, in hex, of the trusted approvers' entries, each preceded by its length in bytes
/// as eight big-endian bytes.
pub fn fingerprint_of(entries: &[String]) -> String {
    let mut bytes = Vec::new();
    for entry in entries {
        bytes.extend_from_slice(&(entry.len() as u64).to_be_bytes());
        bytes.extend_from_slice(entry.as_bytes());
    }
    hex(digest(&SHA256, &bytes).as_ref())
}

/// The trailer that names the evidence format; a commit with it claims approval evidence.
pub const FORMAT_KEY: &str = "Bongos-Approval-Format";
/// The only evidence format version.
pub const FORMAT_VERSION: &str = "1";

const KIND_KEY: &str = "Bongos-Approval-Kind";
const ROW_KEY: &str = "Bongos-Approval-Row";
const GRANT_KEY: &str = "Bongos-Approval-Grant";
const AUTOMATIC_KEY: &str = "Bongos-Approval-Automatic";
const UNSIGNED_KEY: &str = "Bongos-Approval-Unsigned";
const FINGERPRINT_KEY: &str = "Bongos-Approvers-Fingerprint";
const ROOT_KEY: &str = "Bongos-Approvers-Root";

/// Why trailers could not be read as landed evidence.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TrailerError {
    #[error("no approval format trailer")]
    NoFormat,
    #[error("unknown approval format {0}")]
    UnknownFormat(String),
    #[error("bad approval trailers: {0}")]
    Bad(String),
}

/// Whether `trailers` carry the approval format trailer.
pub fn has_format_trailer(trailers: &[(String, String)]) -> bool {
    trailers.iter().any(|(key, _)| key == FORMAT_KEY)
}

/// The commit trailers for `evidence`, in order. Values are percent-encoded, spaces included, so
/// none spans lines and none loses leading or trailing spaces to trailer trimming.
pub fn to_trailer(evidence: &LandedEvidence) -> Vec<(String, String)> {
    let mut out = vec![(FORMAT_KEY.to_string(), FORMAT_VERSION.to_string())];
    let mut push = |key: &str, value: &str| {
        out.push((key.to_string(), encode(value).replace(' ', "%20")));
    };
    match &evidence.approval {
        None => push(KIND_KEY, "none"),
        Some(LandedApproval::Person { rows }) => {
            push(KIND_KEY, "person");
            for row in rows {
                push(ROW_KEY, row);
            }
        }
        Some(LandedApproval::Grant { grant, row }) => {
            push(KIND_KEY, "grant");
            push(GRANT_KEY, grant);
            push(ROW_KEY, row);
        }
        Some(LandedApproval::Automatic { line }) => {
            push(KIND_KEY, "automatic");
            push(AUTOMATIC_KEY, line);
        }
        Some(LandedApproval::Unsigned { names }) => {
            push(KIND_KEY, "unsigned");
            for name in names {
                push(UNSIGNED_KEY, name);
            }
        }
    }
    push(FINGERPRINT_KEY, &evidence.approvers_fingerprint);
    push(ROOT_KEY, &evidence.root_key_id);
    out
}

/// [`to_trailer`] as text, one `Key: value` line each.
pub fn trailer_text(evidence: &LandedEvidence) -> String {
    to_trailer(evidence)
        .into_iter()
        .map(|(key, value)| format!("{key}: {value}\n"))
        .collect()
}

/// The `Key: value` trailer lines of `text`; other lines are skipped.
pub fn parse_trailer_text(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| line.split_once(": "))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

/// Reads [`to_trailer`]'s trailers back. Trailers that are not approval trailers are ignored.
pub fn from_trailer(trailers: &[(String, String)]) -> Result<LandedEvidence, TrailerError> {
    let ours: Vec<(&str, &str)> = trailers
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .filter(|(key, _)| {
            key.starts_with("Bongos-Approval-") || key.starts_with("Bongos-Approvers-")
        })
        .collect();
    let bad = |what: &str| TrailerError::Bad(what.to_string());
    let mut rest = ours.as_slice();
    // Takes the next trailer when it is `key`: `Ok(None)` when it is another one. The position
    // moves only after the value decodes, and a value that does not decode is an error.
    let mut take = |key: &str| -> Result<Option<String>, TrailerError> {
        match rest.split_first() {
            Some(((found, value), tail)) if *found == key => {
                let decoded =
                    decode(value, key).map_err(|_| bad(&format!("bad value for {key}")))?;
                rest = tail;
                Ok(Some(decoded))
            }
            _ => Ok(None),
        }
    };
    let missing = |key: &str| bad(&format!("expected {key}"));

    match ours.first() {
        Some((FORMAT_KEY, FORMAT_VERSION)) => {}
        Some((FORMAT_KEY, other)) => return Err(TrailerError::UnknownFormat(other.to_string())),
        _ if has_format_trailer(trailers) => return Err(bad("the format trailer is not first")),
        _ => return Err(TrailerError::NoFormat),
    }
    take(FORMAT_KEY)?.ok_or_else(|| missing(FORMAT_KEY))?;
    let kind = take(KIND_KEY)?.ok_or_else(|| missing(KIND_KEY))?;
    let approval = match kind.as_str() {
        "none" => None,
        "person" => {
            let mut rows = Vec::new();
            while let Some(row) = take(ROW_KEY)? {
                rows.push(row);
            }
            Some(LandedApproval::Person { rows })
        }
        "grant" => Some(LandedApproval::Grant {
            grant: take(GRANT_KEY)?.ok_or_else(|| missing(GRANT_KEY))?,
            row: take(ROW_KEY)?.ok_or_else(|| missing(ROW_KEY))?,
        }),
        "automatic" => Some(LandedApproval::Automatic {
            line: take(AUTOMATIC_KEY)?.ok_or_else(|| missing(AUTOMATIC_KEY))?,
        }),
        "unsigned" => {
            let mut names = Vec::new();
            while let Some(name) = take(UNSIGNED_KEY)? {
                names.push(name);
            }
            Some(LandedApproval::Unsigned { names })
        }
        _ => return Err(bad("unknown approval kind")),
    };
    let approvers_fingerprint = take(FINGERPRINT_KEY)?.ok_or_else(|| missing(FINGERPRINT_KEY))?;
    let root_key_id = take(ROOT_KEY)?.ok_or_else(|| missing(ROOT_KEY))?;
    if !rest.is_empty() {
        return Err(bad("unexpected approval trailers"));
    }
    Ok(LandedEvidence {
        approval,
        approvers_fingerprint,
        root_key_id,
    })
}
