//! `allowed.toml`, the conversations each project's runs and chat agents may post to without
//! asking: `[projects."<project id>"] conversations = ["C0123", ...]`. A direct message is listed
//! by its conversation id; the person's name is kept beside it in `[projects."<project id>".names]`
//! (conversation id to name), which a reader of the conversations alone ignores.
//!
//! A missing or unreadable file reads as empty. `slack: allow channel` and
//! `slack: disallow channel` are the only writers ([`add_in`], [`remove_in`]): they run on the
//! main thread, keep every other project's entries, and replace the file by writing a temporary
//! file in the same directory and renaming it over the old one, so a failed write leaves the old
//! file as it was. The pickers of those commands live in `allowed`.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use bongos_slack_model::{AllowedList, ConversationId};
use serde::{Deserialize, Serialize};

use crate::connection::{ALLOWED_FILE, allowed_path, default_dir, write_atomic};
use crate::read_data::ConversationEntry;

/// Writes a file of a directory in one step (see [`write_atomic`]).
pub(crate) type WriteFile = fn(&Path, &str, &[u8]) -> io::Result<()>;

#[derive(Default, Deserialize, Serialize)]
struct AllowedFile {
    #[serde(default)]
    projects: BTreeMap<String, ProjectEntry>,
}

#[derive(Default, Deserialize, Serialize)]
struct ProjectEntry {
    #[serde(default)]
    conversations: Vec<String>,
    /// The person of each direct message listed, by conversation id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    names: BTreeMap<String, String>,
}

/// Why `allowed.toml` was not changed. The old file, if any, is left as it was.
#[derive(Debug)]
pub enum AllowedWriteError {
    /// The file exists but could not be read.
    Read(io::Error),
    /// The file is not valid; it is not overwritten.
    Invalid(String),
    /// The new file could not be written.
    Write(io::Error),
}

impl fmt::Display for AllowedWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(error) => write!(f, "Could not read the Slack allowed list: {error}"),
            Self::Invalid(error) => write!(
                f,
                "The Slack allowed list is not valid, so it was not changed: {error}"
            ),
            Self::Write(error) => write!(
                f,
                "Could not write the Slack allowed list; it was not changed: {error}"
            ),
        }
    }
}

impl std::error::Error for AllowedWriteError {}

/// The allowed list of `project` in the application's Slack directory.
pub fn load(project: &str) -> AllowedList {
    load_in(&default_dir(), project)
}

/// Reads `allowed.toml` of `dir`; `Ok(None)` when it is missing.
fn read_file(dir: &Path) -> Result<Option<AllowedFile>, AllowedWriteError> {
    let text = match fs::read_to_string(allowed_path(dir)) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(AllowedWriteError::Read(error)),
    };
    toml::from_str(&text)
        .map(Some)
        .map_err(|error| AllowedWriteError::Invalid(error.to_string()))
}

/// The allowed list of `project` in `allowed.toml` of `dir`; empty when the file is missing or
/// unreadable.
pub fn load_in(dir: &Path, project: &str) -> AllowedList {
    let mut file = match read_file(dir) {
        Ok(Some(file)) => file,
        Ok(None) => return AllowedList::default(),
        Err(error) => {
            log::warn!("{error}");
            return AllowedList::default();
        }
    };
    let conversations = file
        .projects
        .remove(project)
        .map(|entry| entry.conversations)
        .unwrap_or_default();
    AllowedList::new(conversations.into_iter().map(ConversationId))
}

/// The names of the people of the direct messages allowed for `project`, by conversation id.
pub fn names_in(dir: &Path, project: &str) -> BTreeMap<ConversationId, String> {
    let Ok(Some(mut file)) = read_file(dir) else {
        return BTreeMap::new();
    };
    file.projects
        .remove(project)
        .map(|entry| {
            entry
                .names
                .into_iter()
                .map(|(id, name)| (ConversationId(id), name))
                .collect()
        })
        .unwrap_or_default()
}

/// Lists `conversation` for `project` in `allowed.toml` of `dir`, with `person` as the name of a
/// direct message's person. Answers false when it was already listed (a new name is still kept).
pub fn add_in(
    dir: &Path,
    project: &str,
    conversation: &ConversationId,
    person: Option<&str>,
) -> Result<bool, AllowedWriteError> {
    add_with(dir, project, conversation, person, write_atomic)
}

/// [`add_in`], writing through `write`.
pub(crate) fn add_with(
    dir: &Path,
    project: &str,
    conversation: &ConversationId,
    person: Option<&str>,
    write: WriteFile,
) -> Result<bool, AllowedWriteError> {
    let mut file = read_file(dir)?.unwrap_or_default();
    let entry = file.projects.entry(project.to_string()).or_default();
    let id = conversation.as_str().to_string();
    let added = !entry.conversations.contains(&id);
    if added {
        entry.conversations.push(id.clone());
    }
    let named = match person {
        Some(person) => entry.names.insert(id, person.to_string()).as_deref() != Some(person),
        None => false,
    };
    if added || named {
        write_file(dir, &file, write)?;
    }
    Ok(added)
}

/// Takes `conversation` (and its person's name) off the list of `project` in `allowed.toml` of
/// `dir`. Answers false when it was not listed; nothing is written then.
pub fn remove_in(
    dir: &Path,
    project: &str,
    conversation: &ConversationId,
) -> Result<bool, AllowedWriteError> {
    remove_with(dir, project, conversation, write_atomic)
}

/// [`remove_in`], writing through `write`.
pub(crate) fn remove_with(
    dir: &Path,
    project: &str,
    conversation: &ConversationId,
    write: WriteFile,
) -> Result<bool, AllowedWriteError> {
    let Some(mut file) = read_file(dir)? else {
        return Ok(false);
    };
    let Some(entry) = file.projects.get_mut(project) else {
        return Ok(false);
    };
    let id = conversation.as_str();
    let before = entry.conversations.len();
    entry.conversations.retain(|listed| listed != id);
    let removed = entry.conversations.len() != before;
    let unnamed = entry.names.remove(id).is_some();
    if !removed && !unnamed {
        return Ok(false);
    }
    if entry.conversations.is_empty() && entry.names.is_empty() {
        file.projects.remove(project);
    }
    write_file(dir, &file, write)?;
    Ok(removed)
}

fn write_file(dir: &Path, file: &AllowedFile, write: WriteFile) -> Result<(), AllowedWriteError> {
    let text =
        toml::to_string(file).map_err(|error| AllowedWriteError::Invalid(error.to_string()))?;
    write(dir, ALLOWED_FILE, text.as_bytes()).map_err(AllowedWriteError::Write)
}

/// The person of a direct message's picker line (`@name`); `None` for any other conversation.
pub fn person_of(entry: &ConversationEntry) -> Option<String> {
    entry.id.as_str().starts_with('D').then(|| {
        entry
            .label
            .strip_prefix('@')
            .unwrap_or(&entry.label)
            .to_string()
    })
}

/// The picker lines of the conversations in `list`: named as `known` names them, else as `@` and
/// the stored person of a direct message, else by id.
pub fn allowed_entries(
    list: &AllowedList,
    names: &BTreeMap<ConversationId, String>,
    known: &[ConversationEntry],
) -> Vec<ConversationEntry> {
    list.iter()
        .map(|id| {
            let label = known
                .iter()
                .find(|entry| entry.id == *id)
                .map(|entry| entry.label.clone())
                .or_else(|| names.get(id).map(|name| format!("@{name}")))
                .unwrap_or_else(|| id.to_string());
            ConversationEntry {
                label,
                id: id.clone(),
            }
        })
        .collect()
}

/// `slack: allow channel` of `entry` for `project` in `dir`: writes the file and answers what to
/// show.
pub fn allow_in(dir: &Path, project: &str, entry: &ConversationEntry) -> String {
    let person = person_of(entry);
    match add_in(dir, project, &entry.id, person.as_deref()) {
        Ok(true) => format!(
            "Runs and chat agents of {project} may post to {} without asking",
            entry.label
        ),
        Ok(false) => format!("{} was already allowed for {project}", entry.label),
        Err(error) => error.to_string(),
    }
}

/// `slack: disallow channel` of `entry` for `project` in `dir`: writes the file and answers what
/// to show.
pub fn disallow_in(dir: &Path, project: &str, entry: &ConversationEntry) -> String {
    match remove_in(dir, project, &entry.id) {
        Ok(true) => format!(
            "Runs and chat agents of {project} ask again before posting to {}",
            entry.label
        ),
        Ok(false) => format!("{} was not allowed for {project}", entry.label),
        Err(error) => error.to_string(),
    }
}
