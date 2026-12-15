//! Inbox items shared through a remote authority. A local item is published as the record
//! `inbox/<unique>` with its origin machine; another machine's copy of an item published already
//! is kept beside it as the note `notes/<machine>.md`. An item whose target is a path or a
//! process of this machine is machine-only and never published. A remote item is delivered into
//! the local maildir with the header `remote-id: <id>`, which also tells it is never delivered
//! twice (archived ones included) and never published back.

use crate::format::{self, Item};
use crate::maildir::{self, ParseCache, ScanOptions};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io;
use std::path::{Path, PathBuf};

/// The header of a delivered remote item, naming its record.
pub const REMOTE_ID: &str = "remote-id";
/// The header naming the project an item belongs to. Only items naming the project that
/// publishes are published; an item with no project stays local.
pub const PROJECT: &str = "project";
/// The file of a published item that holds the item itself.
pub const ITEM_FILE: &str = "item.md";
/// The key of the publish marker in the authority's `kv` namespace.
pub const PUBLISHED_MARKER: &str = "inbox-published";

/// The file of the note `machine` added to an item published already.
pub fn note_file(machine: &str) -> String {
    format!("notes/{machine}.md")
}

/// One local item, as the publish sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalItem {
    /// The maildir unique name, which is also the item's id on the remote.
    pub id: String,
    pub text: String,
    /// The target is a path or a process of this machine: the item stays local.
    pub machine_only: bool,
}

/// Whether `item`'s target is a path (`/...`, `~/...`) or a process (`pid:`, `process:`) of
/// this machine.
pub fn machine_only(item: &Item) -> bool {
    item.target.as_deref().is_some_and(|target| {
        target.starts_with('/')
            || target.starts_with("~/")
            || target.starts_with("pid:")
            || target.starts_with("process:")
    })
}

fn remote_id(item: &Item) -> Option<&str> {
    item.extra
        .iter()
        .rev()
        .find(|(key, _)| key == REMOTE_ID)
        .map(|(_, value)| value.as_str())
}

fn header<'a>(item: &'a Item, name: &str) -> Option<&'a str> {
    item.extra
        .iter()
        .rev()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn parsed(root: &Path, options: ScanOptions) -> io::Result<Vec<(String, Item)>> {
    let entries = maildir::scan_with(root, options)?;
    let results = ParseCache::new().parse(&entries);
    Ok(entries
        .into_iter()
        .zip(results)
        .filter_map(|(entry, result)| Some((entry.unique, result.as_ref().as_ref().ok()?.clone())))
        .collect())
}

/// The readable items of `new/` and `cur/` made on this machine (no `remote-id`) that belong to
/// `project` (a `project` header naming it), sorted by id.
pub fn local_items(root: &Path, project: &str) -> io::Result<Vec<LocalItem>> {
    Ok(parsed(root, ScanOptions::default())?
        .into_iter()
        .filter(|(_, item)| {
            remote_id(item).is_none()
                && item.body_loaded
                && header(item, PROJECT) == Some(project)
        })
        .map(|(id, item)| LocalItem {
            machine_only: machine_only(&item),
            text: format::render(&item),
            id,
        })
        .collect())
}

/// The ids already in the maildir, archive included: every unique of a local item and every
/// `remote-id` of a delivered one.
pub fn known_ids(root: &Path) -> io::Result<HashSet<String>> {
    let mut known = HashSet::new();
    for (unique, item) in parsed(
        root,
        ScanOptions {
            include_archive: true,
        },
    )? {
        match remote_id(&item) {
            Some(id) => known.insert(id.to_string()),
            None => known.insert(unique),
        };
    }
    Ok(known)
}

/// Delivers the remote item `id` into the maildir with the header `remote-id: <id>`.
pub fn deliver_remote(root: &Path, id: &str, remote: &RemoteItem) -> io::Result<PathBuf> {
    let text = remote.item().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{id} has no {ITEM_FILE}"),
        )
    })?;
    let mut item = format::parse(text.as_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    item.extra.retain(|(key, _)| key != REMOTE_ID);
    item.extra.push((REMOTE_ID.to_string(), id.to_string()));
    maildir::deliver(root, &item)
}

/// The body of the record `inbox/<id>`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteItem {
    /// The machine that published the item.
    pub origin: String,
    /// [`ITEM_FILE`] and each machine's note, by path.
    pub files: BTreeMap<String, String>,
}

impl RemoteItem {
    pub fn new(origin: &str, text: &str) -> Self {
        RemoteItem {
            origin: origin.to_string(),
            files: BTreeMap::from([(ITEM_FILE.to_string(), text.to_string())]),
        }
    }

    pub fn parse(body: &str) -> Result<Self, String> {
        toml::from_str(body).map_err(|error| format!("reading an inbox record: {error}"))
    }

    pub fn render(&self) -> String {
        toml::to_string(self).unwrap_or_default()
    }

    pub fn item(&self) -> Option<&str> {
        self.files.get(ITEM_FILE).map(String::as_str)
    }

    pub fn has_note(&self, machine: &str) -> bool {
        self.files.contains_key(&note_file(machine))
    }

    pub fn with_note(mut self, machine: &str, text: &str) -> Self {
        self.files.insert(note_file(machine), text.to_string());
        self
    }
}

/// What publishing one local item writes, given the record found at its id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Publish {
    /// Write this body, expecting the record absent (`None`) or at the version read.
    Write(String),
    /// The record holds this machine's copy already: nothing to write.
    Done,
}

/// What `machine` publishes for `item` over `found` (the record's body, `None` when absent): the
/// item when absent; nothing when the record is this machine's own earlier publish or already
/// has its note; otherwise the record with this machine's note added. An unreadable record is
/// an error, never overwritten.
pub fn publish(machine: &str, item: &LocalItem, found: Option<&str>) -> Result<Publish, String> {
    let Some(body) = found else {
        return Ok(Publish::Write(
            RemoteItem::new(machine, &item.text).render(),
        ));
    };
    let remote = RemoteItem::parse(body)?;
    if remote.origin == machine || remote.has_note(machine) {
        return Ok(Publish::Done);
    }
    Ok(Publish::Write(
        remote.with_note(machine, &item.text).render(),
    ))
}

/// The marker of the publish of the local items at one handoff.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishMarker {
    pub handoff: u64,
    /// The ids published (or found published) so far.
    pub items: BTreeSet<String>,
    /// Every publishable item was published.
    pub complete: bool,
}

impl PublishMarker {
    /// The marker as stored, for `handoff`: one of another handoff (or none) starts afresh.
    pub fn for_handoff(stored: Option<PublishMarker>, handoff: u64) -> PublishMarker {
        stored
            .filter(|marker| marker.handoff == handoff)
            .unwrap_or(PublishMarker {
                handoff,
                ..PublishMarker::default()
            })
    }
}

#[cfg(test)]
#[path = "remote_tests.rs"]
mod tests;
