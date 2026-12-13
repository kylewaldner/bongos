//! Box notes of a diagram, as plain data and file operations (the tab's commands are in
//! [`crate::view`]): which notes exist and which box each belongs to, how a note is appended to,
//! and what a `[[box-id]]` link points at.
//!
//! The notes of a diagram are the Markdown files under `notes/<slug>/` of its task, the notes its
//! boxes name (`bongos.note`), and the paths its `unattached` list keeps, each only when the file
//! exists. A note belongs to the box that names it; failing that, to the box whose id is its file
//! name (`notes/<slug>/<id>.md`), so a note whose box never got its `bongos.note` (a crash between
//! the note and the canvas write) is still the box's note. A note no box owns is unattached. The
//! badge of a box and the side list both read [`DiagramNotes`], so their counts agree.
//!
//! Nothing here deletes a note, and no note write is ever started without the text it would
//! replace having been read right before: an append re-reads the note just before the rename and
//! starts over on what it finds when an agent or an editor wrote in between.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Component, Path, PathBuf};

use bongos_diagram_model::merge::unattached_notes;
use bongos_diagram_model::notes::{
    NoteHeader, append_dated_heading, box_links, new_note, note_path,
};
use bongos_diagram_model::{Diagram, Node};
use bongos_notes_model::scan;
use bongos_review_model::Clock;
use bongos_work_model::artifacts::normalize;
use bongos_work_model::files::write_atomic_checked;
use bongos_work_model::layout::NOTES_DIR;
use bongos_work_model::notes::is_notes_private;

/// One note as the side list shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteRow {
    /// The path relative to the task's directory, as a box's `bongos.note` writes it.
    pub path: String,
    /// The title heading of the note, or its file name without extension.
    pub title: String,
    /// The targets of the `[[box-id]]` links in the note's text, each once, in the order they
    /// first appear.
    pub links: Vec<String>,
}

/// The distinct targets of the `[[links]]` of the note file `file`; none when it cannot be read.
fn links_of(file: Option<PathBuf>) -> Vec<String> {
    let text = file
        .and_then(|file| std::fs::read_to_string(file).ok())
        .unwrap_or_default();
    let mut targets: Vec<String> = Vec::new();
    for (_, target) in box_links(&text) {
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
    targets
}

/// The notes of one box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxNotes {
    pub box_id: String,
    /// The title of the box.
    pub title: String,
    pub notes: Vec<NoteRow>,
}

/// The notes of a diagram, by box, and the ones whose box is gone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiagramNotes {
    /// The boxes that have notes, in the order of the diagram.
    pub boxes: Vec<BoxNotes>,
    /// The notes no box owns, by path.
    pub unattached: Vec<NoteRow>,
}

impl DiagramNotes {
    /// The notes of the box `box_id`.
    pub fn of_box(&self, box_id: &str) -> &[NoteRow] {
        self.boxes
            .iter()
            .find(|group| group.box_id == box_id)
            .map_or(&[], |group| group.notes.as_slice())
    }

    /// How many notes the box `box_id` has: its badge.
    pub fn count(&self, box_id: &str) -> usize {
        self.of_box(box_id).len()
    }

    /// The badge count of every box that has notes.
    pub fn counts(&self) -> HashMap<String, u32> {
        self.boxes
            .iter()
            .map(|group| (group.box_id.clone(), group.notes.len() as u32))
            .collect()
    }

    /// How many notes there are, attached or not.
    pub fn total(&self) -> usize {
        self.boxes
            .iter()
            .map(|group| group.notes.len())
            .sum::<usize>()
            + self.unattached.len()
    }

    /// The path of the note `box_id` owns, by name or by file name: its first note.
    pub fn note_of(&self, box_id: &str) -> Option<&str> {
        self.of_box(box_id).first().map(|row| row.path.as_str())
    }
}

/// The group the side list shows for notes whose box is gone.
pub const UNATTACHED_HEADING: &str = "Unattached";

/// The file of the note `note` (relative to the task's directory, `/` between names); `None` for
/// a path that is empty or leaves the directory.
pub fn note_file(task_dir: &Path, note: &str) -> Option<PathBuf> {
    let relative = Path::new(note);
    let inside = relative
        .components()
        .all(|component| matches!(component, Component::Normal(_)));
    (inside && !note.is_empty()).then(|| task_dir.join(relative))
}

/// Whether an agent may read or append to `note`: a Markdown file under `notes/<slug>/` of the
/// task, whatever a canvas says its box's note is. The path must be written as its manifest key
/// ([`normalize`]: no `.` or empty names), so no other spelling can dodge its manifest entry, and
/// must not be one of the private files of the notes folder (a name starting with `.`).
pub fn agent_note_path(slug: &str, note: &str) -> bool {
    note.starts_with(&format!("{NOTES_DIR}/{slug}/"))
        && note.ends_with(".md")
        && normalize(note) == note
        && note_file(Path::new(""), note).is_some()
        && !is_notes_private(Path::new(note))
}

/// The file of the note `note` for an agent: [`note_file`], refused when any part of the path
/// below the task's directory is a symbolic link, or when the file it resolves to is not in the
/// task's notes folder. A path whose end does not exist yet is checked as far as it exists.
pub fn agent_note_file(task_dir: &Path, note: &str) -> Option<PathBuf> {
    let file = note_file(task_dir, note)?;
    let mut path = task_dir.to_path_buf();
    for component in Path::new(note).components() {
        path.push(component);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => return None,
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(_) => return None,
        }
    }
    if file.exists() {
        let notes = std::fs::canonicalize(task_dir.join(NOTES_DIR)).ok()?;
        let resolved = std::fs::canonicalize(&file).ok()?;
        if !resolved.starts_with(&notes) {
            return None;
        }
    }
    Some(file)
}

/// Whether the box id can be the name of a note file: one plain name, not hidden.
pub fn valid_box_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 120
        && !id.starts_with('.')
        && !id
            .chars()
            .any(|c| matches!(c, '/' | '\\' | ':' | '\0') || c.is_control())
}

/// The title of a note file from its path: the file name without its extension.
fn stem_title(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".md").unwrap_or(name).to_string()
}

fn explicit_note(node: &Node) -> Option<&str> {
    node.bongos.as_ref()?.note.as_deref()
}

/// The notes that exist for `diagram`, the diagram `slug` of the task in `task_dir`. Reads the
/// disk; call it off the main thread.
pub fn read_notes(task_dir: &Path, slug: &str, diagram: &Diagram) -> DiagramNotes {
    let prefix = format!("{NOTES_DIR}/{slug}/");
    let listing = scan(task_dir);
    let title_of_listed = |path: &str| {
        listing
            .entries
            .iter()
            .find(|entry| entry.path == path)
            .map(|entry| entry.title.clone())
            .filter(|title| !title.is_empty())
    };
    let exists = |path: &str| note_file(task_dir, path).is_some_and(|file| file.is_file());

    let mut found: BTreeMap<String, NoteRow> = BTreeMap::new();
    let add = |path: &str, found: &mut BTreeMap<String, NoteRow>| {
        found.entry(path.to_string()).or_insert_with(|| NoteRow {
            path: path.to_string(),
            title: title_of_listed(path).unwrap_or_else(|| stem_title(path)),
            links: links_of(note_file(task_dir, path)),
        });
    };
    for entry in &listing.entries {
        if entry.path.starts_with(&prefix) && entry.path.ends_with(".md") {
            add(&entry.path, &mut found);
        }
    }
    for node in &diagram.nodes {
        if let Some(note) = explicit_note(node)
            && exists(note)
        {
            add(note, &mut found);
        }
    }
    for note in unattached_notes(diagram) {
        if exists(&note) {
            add(&note, &mut found);
        }
    }

    let mut boxes: Vec<BoxNotes> = Vec::new();
    let mut unattached = Vec::new();
    let mut owned: Vec<(usize, NoteRow)> = Vec::new();
    for (path, row) in found {
        let owner = diagram
            .nodes
            .iter()
            .position(|node| explicit_note(node) == Some(path.as_str()))
            .or_else(|| {
                diagram
                    .nodes
                    .iter()
                    .position(|node| valid_box_id(&node.id) && note_path(slug, &node.id) == path)
            });
        match owner {
            Some(index) => owned.push((index, row)),
            None => unattached.push(row),
        }
    }
    owned.sort_by(|a, b| (a.0, &a.1.path).cmp(&(b.0, &b.1.path)));
    for (index, row) in owned {
        let Some(node) = diagram.nodes.get(index) else {
            continue;
        };
        match boxes.last_mut() {
            Some(group) if group.box_id == node.id => group.notes.push(row),
            _ => boxes.push(BoxNotes {
                box_id: node.id.clone(),
                title: box_title(node),
                notes: vec![row],
            }),
        }
    }
    DiagramNotes { boxes, unattached }
}

/// The title of a box, or its id when it has none.
pub fn box_title(node: &Node) -> String {
    let title = node.title();
    if title.is_empty() {
        node.id.clone()
    } else {
        title
    }
}

/// Where a new note of a box goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// The box has a note already: its path, relative to the task's directory.
    Existing(String),
    /// The box has none; the note is written at `notes/<slug>/<id>.md`.
    New(String),
}

/// The note of `node` of the diagram `slug` in `task_dir`: the one it names when that file is
/// there, else the one its id names, else a new one at the id's path.
pub fn target_of(task_dir: &Path, slug: &str, node: &Node) -> Target {
    let is_file = |note: &str| note_file(task_dir, note).is_some_and(|file| file.is_file());
    if let Some(note) = explicit_note(node)
        && is_file(note)
    {
        return Target::Existing(note.to_string());
    }
    let convention = note_path(slug, &node.id);
    if is_file(&convention) {
        Target::Existing(convention)
    } else {
        Target::New(convention)
    }
}

/// The message of the error a compare before rename gives when the note changed.
const CHANGED: &str = "the note changed while it was being written";

/// How many times an append starts over on a note that changed under it.
pub const APPEND_TRIES: usize = 5;

/// A note after an append.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Appended {
    /// The new text of the note.
    pub text: String,
    /// The byte offset of the empty line under the new heading.
    pub cursor: usize,
}

fn read_text(path: &Path) -> io::Result<String> {
    let bytes = std::fs::read(path)?;
    String::from_utf8(bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "the note is not valid UTF-8, so it is left alone",
        )
    })
}

/// Appends a dated heading to the note at `path` with [`append_dated_heading`], written atomically.
/// The note is read, the new text is made, the note is read again right before the rename
/// (`before_rename` runs there first) and, when it is no longer what was read, everything starts
/// over on the new text, up to [`APPEND_TRIES`] times: a line an agent appended meanwhile is kept.
/// Any failure leaves the note as it was.
pub fn append_heading(
    path: &Path,
    clock: &dyn Clock,
    before_rename: &dyn Fn() -> io::Result<()>,
) -> io::Result<Appended> {
    rewrite_checked(path, before_rename, &|old| {
        append_dated_heading(old, clock, false)
    })
}

/// The text with a `## <date> (agent)` section holding `body` added at the end (see
/// [`append_dated_heading`]), and the byte offset where the section's body starts.
pub fn with_agent_section(old: &str, clock: &dyn Clock, body: &str) -> (String, usize) {
    let (mut text, cursor) = append_dated_heading(old, clock, true);
    text.truncate(cursor);
    text.push_str(body.trim_end());
    text.push_str(bongos_diagram_model::notes::line_ending(old));
    (text, cursor)
}

/// Appends an `(agent)` section holding `body` to the note at `path`, under the rules of
/// [`append_heading`]: one atomic write that starts over when the note changed meanwhile.
pub fn append_agent_section(
    path: &Path,
    clock: &dyn Clock,
    body: &str,
    before_rename: &dyn Fn() -> io::Result<()>,
) -> io::Result<Appended> {
    rewrite_checked(path, before_rename, &|old| {
        with_agent_section(old, clock, body)
    })
}

/// Writes `make(old)` over the note at `path`, `old` being what it holds, in one atomic write.
fn rewrite_checked(
    path: &Path,
    before_rename: &dyn Fn() -> io::Result<()>,
    make: &dyn Fn(&str) -> (String, usize),
) -> io::Result<Appended> {
    for _ in 0..APPEND_TRIES {
        let old = read_text(path)?;
        let (text, cursor) = make(&old);
        let written = write_atomic_checked(path, text.as_bytes(), || {
            before_rename()?;
            if std::fs::read(path)? == old.as_bytes() {
                Ok(())
            } else {
                Err(io::Error::new(io::ErrorKind::WouldBlock, CHANGED))
            }
        });
        match written {
            Ok(()) => return Ok(Appended { text, cursor }),
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock && error.to_string() == CHANGED => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other(format!("{CHANGED}, over and over")))
}

/// The id, and file stem, of the sticky note numbered `number`.
pub fn sticky_id(number: u32) -> String {
    format!("sticky-{number}")
}

/// The number of the sticky note id or file stem `stem` (`sticky-<n>`), if it is one.
fn sticky_number(stem: &str) -> Option<u32> {
    let digits = stem.strip_prefix("sticky-")?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// How many numbers a sticky creation tries past the first before giving up.
pub(crate) const STICKY_TRIES: u32 = 1000;

/// A sticky note just created.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sticky {
    /// Its id, the stem of its file name: `sticky-<n>`.
    pub id: String,
    /// Its path relative to the task's directory, `notes/<slug>/sticky-<n>.md`.
    pub path: String,
    /// What was written.
    pub text: String,
}

/// The notes folder of the diagram `slug` and the highest sticky number listed in it or used as a
/// box id in `taken` (0 when there is none). A missing folder lists nothing. Reads the disk.
pub(crate) fn list_stickies(
    task_dir: &Path,
    slug: &str,
    taken: &[String],
) -> io::Result<(PathBuf, u32)> {
    let folder_key = format!("{NOTES_DIR}/{slug}");
    let folder = note_file(task_dir, &folder_key).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{folder_key} is not a path in the task"),
        )
    })?;
    let mut highest = taken
        .iter()
        .filter_map(|id| sticky_number(id))
        .max()
        .unwrap_or(0);
    match std::fs::read_dir(&folder) {
        Ok(entries) => {
            for entry in entries {
                let name = entry?.file_name();
                let Some(stem) = name.to_str().and_then(|name| name.strip_suffix(".md")) else {
                    continue;
                };
                if let Some(number) = sticky_number(stem) {
                    highest = highest.max(number);
                }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    Ok((folder, highest))
}

/// The first sticky note of the diagram `slug` numbered past `after` whose id is not in `taken`:
/// its number and the note to write, with the header of a box note (its box is `sticky-<n>`, so
/// [`read_notes`] gives it to the box with that id).
pub(crate) fn next_sticky(slug: &str, after: u32, taken: &[String]) -> io::Result<(u32, Sticky)> {
    let mut number = after;
    loop {
        number = number
            .checked_add(1)
            .ok_or_else(|| io::Error::other("no sticky note number is left"))?;
        let id = sticky_id(number);
        if taken.contains(&id) {
            continue;
        }
        let header = NoteHeader {
            diagram: crate::store::disk::canvas_key(slug),
            box_id: id.clone(),
            code: None,
            hunks: Vec::new(),
        };
        let text = new_note(&format!("Sticky {number}"), &header);
        let path = note_path(slug, &id);
        return Ok((number, Sticky { id, path, text }));
    }
}

/// The error of a sticky creation that tried [`STICKY_TRIES`] numbers past the first, all taken.
pub(crate) fn stickies_taken() -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        "every sticky note number tried was taken",
    )
}

/// Creates a new sticky note of the diagram `slug` of the task in `task_dir`, with no manifest
/// entry: `notes/<slug>/sticky-<n>.md`, `<n>` one past the highest sticky number listed in the
/// notes folder or used as a box id in `taken` (see [`next_sticky`]). The folder is made when it
/// is missing. The tab writes its sticky notes through the work store instead, so a note of a
/// human-only diagram is hidden before it appears; this is the same numbering on its own.
///
/// The file is written by [`write_new`](crate::write_new::write_new), which never replaces a
/// file: when another writer (a second tab, an agent) took `<n>` after the listing, the write
/// fails with `AlreadyExists` and the next number is tried, so no note is ever replaced. Any
/// other failure leaves no note and no temporary file. Reads and writes the disk; call it off the
/// main thread.
pub fn create_sticky(task_dir: &Path, slug: &str, taken: &[String]) -> io::Result<Sticky> {
    create_sticky_with(task_dir, slug, taken, &|| Ok(()), &|path, bytes| {
        crate::write_new::write_new(path, bytes)
    })
}

/// [`create_sticky`] with seams for tests: `after_listing` runs once the folder is listed, before
/// any write, and `write` is the no-replace write.
pub(crate) fn create_sticky_with(
    task_dir: &Path,
    slug: &str,
    taken: &[String],
    after_listing: &dyn Fn() -> io::Result<()>,
    write: &dyn Fn(&Path, &[u8]) -> io::Result<()>,
) -> io::Result<Sticky> {
    let (folder, mut number) = list_stickies(task_dir, slug, taken)?;
    after_listing()?;
    std::fs::create_dir_all(&folder)?;
    for _ in 0..=STICKY_TRIES {
        let (next, sticky) = next_sticky(slug, number, taken)?;
        number = next;
        match write(
            &folder.join(format!("{}.md", sticky.id)),
            sticky.text.as_bytes(),
        ) {
            Ok(()) => return Ok(sticky),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(stickies_taken())
}

/// The row and column (both from 0, the column in bytes) of the byte offset `at` of `text`.
pub fn row_and_column(text: &str, at: usize) -> (u32, u32) {
    let before = text.get(..at.min(text.len())).unwrap_or_default();
    let row = before.matches('\n').count() as u32;
    let column = before.len() - before.rfind('\n').map_or(0, |newline| newline + 1);
    (row, column as u32)
}

/// The id of the box a `[[link]]` of `text` that covers the byte offset `at` points at.
pub fn link_at(text: &str, at: usize) -> Option<String> {
    box_links(text)
        .into_iter()
        .find(|(span, _)| span.contains(&at))
        .map(|(_, target)| target)
}

/// The id of the box a link target names: the box with that id, else the only box with that
/// title (compared without case). `None` when no box or several do.
pub fn resolve_link(diagram: &Diagram, target: &str) -> Option<String> {
    let target = target.trim();
    if target.is_empty() {
        return None;
    }
    if let Some(node) = diagram.nodes.iter().find(|node| node.id == target) {
        return Some(node.id.clone());
    }
    let mut by_title = diagram
        .nodes
        .iter()
        .filter(|node| node.title().to_lowercase() == target.to_lowercase());
    let first = by_title.next()?;
    by_title.next().is_none().then(|| first.id.clone())
}

/// Registers this part of diagrams; nothing to register: the note commands are the tab's.
pub fn register(_cx: &mut gpui::App) {}

#[cfg(test)]
#[path = "notes_tests.rs"]
mod tests;
