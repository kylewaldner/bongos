//! What a person confirmed of a profile on this machine, and how the profile on master compares
//! with it.
//!
//! A confirmation is a byte copy of the whole profile folder at the master commit a person was
//! shown, plus a record `{ commit, at, by, files }` holding the sha256 of every file. Every
//! process a profile starts runs from that copy, never from master, so a landed script change
//! runs nowhere until a person reviews it.
//!
//! [`compare`] is pure: it takes master's files and the confirmed copy as read, and tells
//! whether they are the same, which files differ, and which of those are scripts. A confirmed
//! file whose bytes do not match its own record (a crash between two writes, or an edit by hand)
//! counts as changed, so the next install reviews it again.
//!
//! "Scripts" are every file a profile runs: the files `run_command` names (`script`, `skip_if`,
//! `undo`), the probes of `[[requirement]]`, the hooks, every file under `schedulers/`, and
//! `profile.toml` itself (it holds tool version commands and command arguments).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::format::{Profile, parse_profile};

/// The profile file inside a profile folder.
pub const PROFILE_FILE: &str = "profile.toml";
/// The folder of scheduler adapters inside a profile folder; every file in it is a script.
pub const SCHEDULERS_FOLDER: &str = "schedulers";
/// The schema number of a confirmation record.
pub const RECORD_SCHEMA: u32 = 1;

/// A path inside a profile folder, `/`-separated, with no `.` or `..` part.
pub type RelPath = String;

/// The files of a profile folder: path inside the folder to bytes.
pub type Files = BTreeMap<RelPath, Vec<u8>>;

/// `confirmed.toml`: which commit was confirmed, when, by whom, and the sha256 of every file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub schema: u32,
    /// The master commit the person was shown.
    pub commit: String,
    /// When the person confirmed (RFC 3339).
    pub at: String,
    /// Who confirmed.
    pub by: String,
    /// The sha256 (lowercase hex) of every confirmed file, by path inside the folder.
    pub files: BTreeMap<RelPath, String>,
}

impl Record {
    /// The record of confirming `files` at `commit`.
    pub fn new(commit: &str, at: &str, by: &str, files: &Files) -> Self {
        Self {
            schema: RECORD_SCHEMA,
            commit: commit.to_string(),
            at: at.to_string(),
            by: by.to_string(),
            files: files
                .iter()
                .map(|(path, bytes)| (path.clone(), sha256_hex(bytes)))
                .collect(),
        }
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let record: Self = toml::from_str(text).map_err(|error| error.to_string())?;
        if record.schema != RECORD_SCHEMA {
            return Err(format!(
                "schema {} is not supported; this version reads schema {RECORD_SCHEMA}",
                record.schema
            ));
        }
        Ok(record)
    }

    pub fn to_toml(&self) -> Result<String, String> {
        toml::to_string(self).map_err(|error| error.to_string())
    }
}

/// A confirmed copy as read from this machine: its record and the bytes found for each file the
/// record names (a file that is missing is absent from `files`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Confirmed {
    pub record: Record,
    pub files: Files,
}

impl Confirmed {
    /// Whether the copy holds `path` with the bytes its record names.
    pub fn intact(&self, path: &str) -> bool {
        match (self.record.files.get(path), self.files.get(path)) {
            (Some(sha), Some(bytes)) => *sha == sha256_hex(bytes),
            _ => false,
        }
    }

    /// The files of the record the copy does not hold with the recorded bytes.
    pub fn mismatched(&self) -> Vec<RelPath> {
        self.record
            .files
            .keys()
            .filter(|path| !self.intact(path))
            .cloned()
            .collect()
    }

    /// The confirmed profile, only when `profile.toml` matches the record and parses.
    pub fn profile(&self) -> Option<Profile> {
        if !self.intact(PROFILE_FILE) {
            return None;
        }
        parse_file(self.files.get(PROFILE_FILE)?)
    }
}

/// How master's profile folder compares with the confirmed copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Comparison {
    /// Nothing was ever confirmed for this profile on this machine.
    Never,
    /// Master holds exactly the confirmed bytes, and the copy matches its record.
    Same,
    /// Some files differ: added, removed or changed on master, or not matching the record in
    /// the copy. `scripts_changed` is the part of `changed` that are scripts.
    Differs {
        changed: Vec<RelPath>,
        scripts_changed: Vec<RelPath>,
    },
}

impl Comparison {
    /// The status line of a comparison, for the settings view and verify; `None` when there is
    /// nothing to say.
    pub fn status(&self) -> Option<String> {
        match self {
            Self::Never => Some("not confirmed on this machine; nothing of it runs".to_string()),
            Self::Same => None,
            Self::Differs {
                changed,
                scripts_changed,
            } => Some(if scripts_changed.is_empty() {
                changed_since(changed.len(), "file")
            } else {
                changed_since(scripts_changed.len(), "script")
            }),
        }
    }
}

/// "1 script changed since you confirmed it", "2 scripts changed since you confirmed them".
fn changed_since(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun} changed since you confirmed it")
    } else {
        format!("{count} {noun}s changed since you confirmed them")
    }
}

/// Compares master's profile folder with the confirmed copy of the same profile.
pub fn compare(master_files: &Files, confirmed: Option<&Confirmed>) -> Comparison {
    let Some(confirmed) = confirmed else {
        return Comparison::Never;
    };
    let mut changed: BTreeSet<RelPath> = BTreeSet::new();
    let paths: BTreeSet<&RelPath> = master_files
        .keys()
        .chain(confirmed.record.files.keys())
        .collect();
    for path in paths {
        let on_master = master_files.get(path).map(|bytes| sha256_hex(bytes));
        if on_master.as_ref() != confirmed.record.files.get(path) {
            changed.insert(path.clone());
        }
    }
    changed.extend(confirmed.mismatched());
    if changed.is_empty() {
        return Comparison::Same;
    }
    // A file is a script when either side's profile runs it.
    let mut named = BTreeSet::new();
    for bytes in [
        master_files.get(PROFILE_FILE),
        confirmed.files.get(PROFILE_FILE),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(profile) = parse_file(bytes) {
            named.extend(scripts(&profile));
        }
    }
    let scripts_changed = changed
        .iter()
        .filter(|path| is_script(path, &named))
        .cloned()
        .collect();
    Comparison::Differs {
        changed: changed.into_iter().collect(),
        scripts_changed,
    }
}

/// The files `profile` names as scripts it runs (normalized); `profile.toml` and the files
/// under `schedulers/` are scripts too, see [`is_script`].
pub fn scripts(profile: &Profile) -> BTreeSet<RelPath> {
    let mut named: Vec<&str> = Vec::new();
    named.extend(profile.hooks.all.values().map(String::as_str));
    for hooks in profile.hooks.kinds.values() {
        named.extend(hooks.values().map(String::as_str));
    }
    named.extend(profile.requirement.iter().map(|r| r.probe.as_str()));
    for action in &profile.install {
        if let Some(command) = &action.run_command {
            named.push(&command.script);
            named.extend(command.skip_if.as_deref());
            named.extend(command.undo.as_deref());
        }
    }
    named.into_iter().filter_map(normalize).collect()
}

/// Whether `path` (normalized) is a script, given the scripts a profile names.
pub fn is_script(path: &str, named: &BTreeSet<RelPath>) -> bool {
    path == PROFILE_FILE
        || path
            .strip_prefix(SCHEDULERS_FOLDER)
            .is_some_and(|rest| rest.starts_with('/'))
        || named.contains(path)
}

/// The script of hook point `point` for a lane of kind `kind`: `[hooks.kinds.<kind>]` first,
/// then `[hooks]`.
pub fn hook_for<'a>(profile: &'a Profile, kind: &str, point: &str) -> Option<&'a str> {
    profile
        .hooks
        .kinds
        .get(kind)
        .and_then(|hooks| hooks.get(point))
        .or_else(|| profile.hooks.all.get(point))
        .map(String::as_str)
}

/// `path` as a path inside a profile folder: `/`-separated with `.` and empty parts dropped;
/// `None` when it is absolute, has `..` or a backslash, or names nothing.
pub fn normalize(path: &str) -> Option<RelPath> {
    if path.starts_with('/') || path.starts_with('~') || path.contains('\\') {
        return None;
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return None;
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            part => parts.push(part),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// The sha256 of `bytes` in lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn parse_file(bytes: &[u8]) -> Option<Profile> {
    let text = std::str::from_utf8(bytes).ok()?;
    parse_profile(PROFILE_FILE, text).ok()
}
