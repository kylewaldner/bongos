//! Scanning a task or project directory's `notes/` folder.

use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::SystemTime;

use bongos_work_model::layout::{LINK_SUFFIX, NOTES_DIR};
use bongos_work_model::notes::{default_note, note_title};
use chrono::{DateTime, Utc};

use crate::link::{LinkKind, NoteLink};

/// How many bytes of a note are read to find its title.
const TITLE_WINDOW: u64 = 64 * 1024;

/// What a note is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteKind {
    /// A markdown file that lives here.
    Text,
    /// A markdown file pulled from a Notion page, kept in step with `url`.
    NotionLocal {
        url: String,
    },
    Link,
    NotionPage,
    NotionDatabase,
}

impl NoteKind {
    /// The word shown for the kind.
    pub fn word(&self) -> &'static str {
        match self {
            NoteKind::Text => "text",
            NoteKind::NotionLocal { .. } => "notion page (local)",
            NoteKind::Link => "link",
            NoteKind::NotionPage => "notion link",
            NoteKind::NotionDatabase => "notion database",
        }
    }
}

/// One note of a scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// `notes/<path relative to the notes folder>`, the form references use.
    pub path: String,
    /// The subfolder of `notes/` a text note sits in, when it sits in one.
    pub group: Option<String>,
    pub title: String,
    pub kind: NoteKind,
    /// The file's modified time; for a link, its `added` time when it has one.
    pub modified: SystemTime,
    pub is_default: bool,
    /// Whether the note is human-only. The scan cannot know; the caller sets it (see
    /// [`Listing::mark_locked`]) from wherever visibility comes from.
    pub locked: bool,
}

/// The notes of one scope, sorted by path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub entries: Vec<Entry>,
}

impl Listing {
    /// Sets `locked` on every entry for which `is_locked` returns true.
    pub fn mark_locked(&mut self, is_locked: impl Fn(&Entry) -> bool) {
        for entry in &mut self.entries {
            entry.locked = is_locked(entry);
        }
    }
}

/// Lists the notes under `<dir>/notes/`, recursively. Hidden names (those starting with `.`:
/// the trash, the manifest, sidecars) are skipped, as is anything that is neither a `*.md` file
/// nor a `*.link.toml` file, and any file that cannot be read or parsed. A missing folder is an
/// empty listing.
pub fn scan(dir: &Path) -> Listing {
    let notes = dir.join(NOTES_DIR);
    let mut entries = Vec::new();
    walk(&notes, Path::new(""), &mut entries);
    let default = default_note(dir);
    for entry in &mut entries {
        entry.is_default = default
            .as_ref()
            .is_some_and(|path| path == &dir.join(&entry.path));
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Listing { entries }
}

fn walk(notes: &Path, relative: &Path, entries: &mut Vec<Entry>) {
    let Ok(read_dir) = fs::read_dir(notes.join(relative)) else {
        return;
    };
    for item in read_dir.flatten() {
        let name = item.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if is_hidden(name) {
            continue;
        }
        let relative = relative.join(name);
        let Ok(file_type) = fs::metadata(item.path()).map(|meta| meta.file_type()) else {
            continue;
        };
        if file_type.is_dir() {
            walk(notes, &relative, entries);
        } else if file_type.is_file() {
            if let Some(entry) = read_entry(notes, &relative, name) {
                entries.push(entry);
            }
        }
    }
}

/// Whether a name under `notes/` is left out of every listing and count: a hidden name (the
/// trash, the manifest, sidecars).
pub fn is_hidden(name: &str) -> bool {
    name.starts_with('.')
}

/// Whether the file `name` can be a note: a `*.md` or a `*.link.toml` file.
pub fn is_note_name(name: &str) -> bool {
    name.ends_with(LINK_SUFFIX) || name.ends_with(".md")
}

/// The name of the sidecar that marks the note `name` as pulled from Notion.
pub fn sidecar_name(name: &str) -> String {
    format!(".{name}.notion.toml")
}

/// How many bytes of a text note [`entry_from_text`] needs to find its title.
pub const TITLE_BYTES: usize = TITLE_WINDOW as usize;

fn read_entry(notes: &Path, relative: &Path, name: &str) -> Option<Entry> {
    let full = notes.join(relative);
    let modified = fs::metadata(&full).ok()?.modified().ok()?;
    if name.ends_with(LINK_SUFFIX) {
        let text = fs::read_to_string(&full).ok()?;
        return entry_from_text(relative, name, &text, modified, None);
    }
    let mut bytes = Vec::new();
    fs::File::open(&full)
        .ok()?
        .take(TITLE_WINDOW)
        .read_to_end(&mut bytes)
        .ok()?;
    let sidecar = fs::read_to_string(full.with_file_name(sidecar_name(name))).ok();
    entry_from_text(
        relative,
        name,
        &String::from_utf8_lossy(&bytes),
        modified,
        sidecar.as_deref(),
    )
}

/// The note at `relative` (a path under `notes/` whose last name is `name`) from what its file
/// holds: for a text note at least its first [`TITLE_BYTES`] bytes, with the text of its sidecar
/// when it has one. `None` for a file that is not a note or a link that does not parse. This is
/// what [`scan`] does for each file, for callers that read the files another way.
pub fn entry_from_text(
    relative: &Path,
    name: &str,
    text: &str,
    modified: SystemTime,
    sidecar: Option<&str>,
) -> Option<Entry> {
    let path = format!(
        "{NOTES_DIR}/{}",
        relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
    );
    if let Some(stem) = name.strip_suffix(LINK_SUFFIX) {
        let link = NoteLink::parse(text).ok()?;
        let kind = match link.resolved_kind() {
            LinkKind::Page => NoteKind::NotionPage,
            LinkKind::Database => NoteKind::NotionDatabase,
            LinkKind::Link => NoteKind::Link,
        };
        let modified = link
            .added
            .as_deref()
            .and_then(|added| DateTime::parse_from_rfc3339(added).ok())
            .map(|added| SystemTime::from(added.with_timezone(&Utc)))
            .unwrap_or(modified);
        let title = if link.title.trim().is_empty() {
            stem.to_string()
        } else {
            link.title
        };
        return Some(Entry {
            path,
            group: None,
            title,
            kind,
            modified,
            is_default: false,
            locked: false,
        });
    }
    let stem = name.strip_suffix(".md")?;
    let title = note_title(text).unwrap_or_else(|| stem.to_string());
    let kind = match sidecar.and_then(sidecar_url) {
        Some(url) => NoteKind::NotionLocal { url },
        None => NoteKind::Text,
    };
    let group = relative
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(|parent| parent.to_string_lossy().replace('\\', "/"));
    Some(Entry {
        path,
        group,
        title,
        kind,
        modified,
        is_default: false,
        locked: false,
    })
}

/// The `url` of a sidecar (`.<name>.notion.toml`), from its text.
fn sidecar_url(sidecar: &str) -> Option<String> {
    let table: toml::Table = toml::from_str(sidecar).ok()?;
    table.get("url")?.as_str().map(str::to_string)
}
