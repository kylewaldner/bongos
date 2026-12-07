//! Pulling a Notion page into a markdown note, without any UI: what a pull is about to do
//! ([`plan`]), the snapshot it records ([`build_snapshot`]) and the files it writes
//! ([`write_pulled`]).
//!
//! The write order is what keeps a pull from losing a file or a link. The new snapshot goes to
//! `<sidecar>.pending` first, then the markdown is replaced atomically, then the pending file is
//! renamed over the sidecar. A crash in between leaves a pending file that
//! `bongos_notion_model::recover` finishes or throws away on the next command, and never a note
//! without the snapshot that describes it. A first pull moves the link record to the trash last,
//! so the link is never gone before the note is complete; a crash between the two leaves both,
//! and the next pull of the link finds the note by its page id and re-pulls into it.
//!
//! Everything here is file and model work; the fetch and the Work store's writer are the
//! caller's. Nothing here reads the clock.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use bongos_notes_model::{LinkKind, NoteKind, NoteLink, scan};
use bongos_notion_model::snapshot::sidecar_path;
use bongos_notion_model::{
    Block, BlockId, PageId, PageTree, Recovery, Snapshot, SnapshotBlock, SnapshotError,
    SnapshotPaths, block_hash, has_local_edits, local_hash, parse_page, promote, recover, render,
    write_pending,
};
use bongos_work_model::files::write_atomic;
use bongos_work_model::layout::{LINK_SUFFIX, NOTES_DIR, TRASH_DIR};

/// What a pull of a database link says; databases are never synced.
pub const DATABASE_MESSAGE: &str = "Notion databases are not synced; open it in the browser.";

/// What a pull of a link that is not a Notion page says.
pub const NOT_A_PAGE_MESSAGE: &str = "This link is not a Notion page.";

/// What a pull of a note that has no sidecar says.
pub fn not_pulled_message(file: &str) -> String {
    format!("{file} was not pulled from Notion.")
}

/// A pull that can go ahead, decided from the files alone.
#[derive(Clone, Debug, PartialEq)]
pub enum Plan {
    /// The first pull of a link record into a new note.
    First(FirstPull),
    /// A pull into a note that is already pulled.
    Repull(Repull),
}

/// The first pull of a link record.
#[derive(Clone, Debug, PartialEq)]
pub struct FirstPull {
    pub link_path: PathBuf,
    /// The link's name in the notes folder, such as `spec.link.toml`.
    pub link_name: String,
    pub link: NoteLink,
    pub page: PageId,
}

impl FirstPull {
    /// The link's name without `.link.toml`.
    pub fn stem(&self) -> &str {
        self.link_name
            .strip_suffix(LINK_SUFFIX)
            .unwrap_or(&self.link_name)
    }

    /// The name, without `.md`, the pulled note should take: the link's own, unless its title is
    /// only the URL still waiting for the real one, when it is the page title's slug.
    pub fn base_name(&self, page_title: &str) -> String {
        if self.link.title_pending() {
            let slug = bongos_work_model::slug::slugify(page_title);
            if !slug.is_empty() {
                return slug;
            }
        }
        self.stem().to_string()
    }
}

/// A pull into a pulled note.
#[derive(Clone, Debug, PartialEq)]
pub struct Repull {
    pub note: PathBuf,
    pub sidecar: Snapshot,
    pub page: PageId,
    /// Whether the markdown differs from what the last pull or push left.
    pub local_edits: bool,
    /// The markdown the plan read, byte for byte; a merge refuses to write over a file that no
    /// longer holds it.
    pub markdown: Vec<u8>,
    /// A link record of the same page that an interrupted first pull left behind, to be moved to
    /// the trash once the note is written: its path and its name in the notes folder.
    pub stale_link: Option<(PathBuf, String)>,
}

impl Plan {
    pub fn page(&self) -> &PageId {
        match self {
            Plan::First(first) => &first.page,
            Plan::Repull(repull) => &repull.page,
        }
    }

    /// What error messages call the page: its title as the link or sidecar has it, else its URL.
    pub fn subject(&self) -> String {
        let (title, url) = match self {
            Plan::First(first) => (first.link.title.as_str(), first.link.url.as_str()),
            Plan::Repull(repull) => (repull.sidecar.title.as_str(), repull.sidecar.url.as_str()),
        };
        let subject = if title.trim().is_empty() { url } else { title };
        subject.to_string()
    }

    /// The note an existing pull writes into.
    pub fn note(&self) -> Option<&Path> {
        match self {
            Plan::First(_) => None,
            Plan::Repull(repull) => Some(&repull.note),
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// A short name for the document at `path`, for a message that cannot wait for the plan: the
/// title of a link record, else the file name.
pub fn quick_title(path: &Path) -> String {
    if file_name(path).ends_with(LINK_SUFFIX)
        && let Ok(text) = fs::read_to_string(path)
        && let Ok(link) = NoteLink::parse(&text)
        && !link.title.trim().is_empty()
    {
        return link.title;
    }
    file_name(path)
}

/// Runs [`bongos_notion_model::recover`] on every note of the scope that an interrupted pull left
/// a pending snapshot or a creating marker beside, so a note whose pull got as far as the
/// markdown is a pulled note again before anything looks for it, and a pending snapshot whose
/// markdown never came does not keep its name taken.
pub fn recover_scope(scope_dir: &Path) -> Result<Vec<Recovery>, SnapshotError> {
    let mut notes = Vec::new();
    collect_interrupted(&scope_dir.join(NOTES_DIR), &mut notes);
    notes.sort();
    notes
        .into_iter()
        .map(|note| recover(&SnapshotPaths::for_note(&note)))
        .collect()
}

/// The notes under `folder` with a pending snapshot (`.<name>.notion.toml.pending`) or a creating
/// marker (`.<name>.notion.creating`) beside them, whether or not the note exists.
fn collect_interrupted(folder: &Path, notes: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == TRASH_DIR {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_interrupted(&entry.path(), notes);
            continue;
        }
        let owner = name.strip_prefix('.').and_then(|rest| {
            rest.strip_suffix(".notion.toml.pending")
                .or_else(|| rest.strip_suffix(".notion.creating"))
        });
        if let Some(owner) = owner
            && owner.ends_with(".md")
        {
            let note = folder.join(owner);
            if !notes.contains(&note) {
                notes.push(note);
            }
        }
    }
}

/// The pulled note of the scope whose sidecar names `page`.
fn pulled_note_of(scope_dir: &Path, page: &PageId) -> Option<(PathBuf, Snapshot)> {
    scan(scope_dir).entries.into_iter().find_map(|entry| {
        if !matches!(entry.kind, NoteKind::NotionLocal { .. }) {
            return None;
        }
        let note = scope_dir.join(&entry.path);
        let sidecar = Snapshot::read(&sidecar_path(&note)).ok()?;
        (parse_page(&sidecar.page_id).ok()? == *page).then_some((note, sidecar))
    })
}

/// Decides what a pull of `path` (a link record, or a pulled note) in `scope_dir` is, and runs the
/// crash recovery that comes before any command on a document. Writes nothing else. The error is
/// the message to show. The app calls it on the Work store's writer, where it never runs between
/// the writes of another pull of the scope, whose pending snapshot it would otherwise take for
/// an interrupted one.
pub fn plan(scope_dir: &Path, path: &Path) -> Result<Plan, String> {
    let name = file_name(path);
    if name.ends_with(LINK_SUFFIX) {
        plan_link(scope_dir, path, name)
    } else {
        plan_note(path, name)
    }
}

fn plan_link(scope_dir: &Path, path: &Path, name: String) -> Result<Plan, String> {
    let text = fs::read_to_string(path).map_err(|error| format!("Cannot read {name}: {error}"))?;
    let link = NoteLink::parse(&text).map_err(|error| format!("Cannot read {name}: {error}"))?;
    match link.resolved_kind() {
        LinkKind::Database => return Err(DATABASE_MESSAGE.to_string()),
        LinkKind::Link => return Err(NOT_A_PAGE_MESSAGE.to_string()),
        LinkKind::Page => {}
    }
    let page = parse_page(&link.url)
        .map_err(|_| format!("{} is not the address of a Notion page.", link.url))?;
    recover_scope(scope_dir).map_err(|error| error.to_string())?;
    if let Some((note, sidecar)) = pulled_note_of(scope_dir, &page) {
        return repull_of(note, sidecar, page, Some((path.to_path_buf(), name)));
    }
    Ok(Plan::First(FirstPull {
        link_path: path.to_path_buf(),
        link_name: name,
        link,
        page,
    }))
}

fn plan_note(path: &Path, name: String) -> Result<Plan, String> {
    let paths = SnapshotPaths::for_note(path);
    recover(&paths).map_err(|error| error.to_string())?;
    if !paths.sidecar.exists() {
        return Err(not_pulled_message(&name));
    }
    let sidecar = Snapshot::read(&paths.sidecar).map_err(|error| error.to_string())?;
    let page = parse_page(&sidecar.page_id)
        .or_else(|_| parse_page(&sidecar.url))
        .map_err(|_| format!("The snapshot of {name} names no Notion page."))?;
    repull_of(path.to_path_buf(), sidecar, page, None)
}

fn repull_of(
    note: PathBuf,
    sidecar: Snapshot,
    page: PageId,
    stale_link: Option<(PathBuf, String)>,
) -> Result<Plan, String> {
    let markdown =
        fs::read(&note).map_err(|error| format!("Cannot read {}: {error}", file_name(&note)))?;
    let local_edits = has_local_edits(&markdown, &sidecar);
    Ok(Plan::Repull(Repull {
        note,
        sidecar,
        page,
        local_edits,
        markdown,
        stale_link,
    }))
}

fn collect_hashes(blocks: &[Block], hashes: &mut HashMap<String, String>) {
    for block in blocks {
        hashes.insert(block.id.to_string(), block_hash(block));
        collect_hashes(&block.children, hashes);
    }
}

fn record_block(
    snapshot: &mut Snapshot,
    parent: Option<&BlockId>,
    block: &render::RenderedBlock,
    hashes: &HashMap<String, String>,
) {
    snapshot.blocks.push(SnapshotBlock {
        id: block.id.to_string(),
        parent: parent.map(BlockId::to_string).unwrap_or_default(),
        kind: block.kind.as_type_str().to_string(),
        markdown: block.markdown.clone(),
        hash: hashes.get(block.id.as_str()).cloned().unwrap_or_default(),
        lossy: block.lossy,
        opaque: block.placeholder,
        extra: Default::default(),
    });
    for child in &block.children {
        record_block(snapshot, Some(&block.id), child, hashes);
    }
}

/// The snapshot of the page just fetched and rendered: one entry per rendered block. `url` is
/// the address the note is kept in step with and `pulled_at` the display time of the pull. When
/// the note was pulled before, `previous` hands its keys this version does not know over to the
/// new snapshot. `local_hash` is left for [`write_pulled`], which knows the markdown.
pub fn build_snapshot(
    tree: &PageTree,
    rendered: &render::Rendered,
    url: &str,
    pulled_at: &str,
    previous: Option<&Snapshot>,
) -> Snapshot {
    let mut snapshot = Snapshot::new(url, tree.page.id.as_str());
    snapshot.title = tree.page.title.clone();
    snapshot.pulled_at = pulled_at.to_string();
    snapshot.page_edited = tree.page.last_edited_time.clone();
    if let Some(previous) = previous {
        snapshot.extra = previous.extra.clone();
    }
    let mut hashes = HashMap::new();
    collect_hashes(&tree.blocks, &mut hashes);
    for block in &rendered.blocks {
        record_block(&mut snapshot, None, block, &hashes);
    }
    snapshot
}

/// Whether [`write_pulled`] makes a new note or replaces a pulled one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The markdown file must not exist; nothing is written when it does.
    Create,
    /// The markdown file is replaced.
    Replace,
}

fn write_error(path: &Path, source: io::Error) -> SnapshotError {
    SnapshotError::Write {
        path: path.to_path_buf(),
        source,
    }
}

/// Writes a pulled note: the pending snapshot first, then the markdown atomically, then the
/// pending snapshot over the sidecar. `snapshot.local_hash` is set to the hash of `markdown`.
/// When the markdown cannot be written the pending snapshot is removed again and the note is as
/// it was. When the last rename fails the pending snapshot stays, and the next command's recovery
/// finishes it.
pub fn write_pulled(
    markdown_path: &Path,
    markdown: &str,
    snapshot: &mut Snapshot,
    mode: Mode,
) -> Result<(), SnapshotError> {
    if mode == Mode::Create && markdown_path.symlink_metadata().is_ok() {
        return Err(write_error(
            markdown_path,
            io::Error::new(io::ErrorKind::AlreadyExists, "the file already exists"),
        ));
    }
    snapshot.local_hash = local_hash(markdown);
    write_files(markdown_path, markdown, snapshot)
}

/// Writes the result of a merge over a pulled note, with `snapshot` (the page as just fetched) as
/// the new base. Like [`write_pulled`] except for `snapshot.local_hash`: it is the hash of
/// `remote_markdown`, the file a clean pull of this page writes, and not of `merged`. The merged
/// file differs from the page by the local edits that are not in Notion yet, so the next command
/// must see local edits (a re-pull merges again instead of replacing the file, a push sends the
/// difference). A crash between the markdown and the sidecar leaves a pending snapshot whose hash
/// does not match the file; recovery drops it and the old sidecar, which also reports local
/// edits, still describes the file, so the next merge starts from the old base again.
pub fn write_merged(
    markdown_path: &Path,
    merged: &str,
    remote_markdown: &str,
    snapshot: &mut Snapshot,
) -> Result<(), SnapshotError> {
    snapshot.local_hash = local_hash(remote_markdown);
    write_files(markdown_path, merged, snapshot)
}

fn write_files(
    markdown_path: &Path,
    markdown: &str,
    snapshot: &Snapshot,
) -> Result<(), SnapshotError> {
    let sidecar = sidecar_path(markdown_path);
    let pending = write_pending(&sidecar, snapshot)?;
    if let Err(error) = write_atomic(markdown_path, markdown.as_bytes()) {
        fs::remove_file(&pending).ok();
        return Err(write_error(markdown_path, error));
    }
    promote(&sidecar).map_err(|error| write_error(&sidecar, error))
}

/// The path of a note relative to the notes folder of `scope_dir`, as the trash takes it.
pub fn notes_relative(scope_dir: &Path, path: &Path) -> Option<String> {
    path.strip_prefix(scope_dir.join(NOTES_DIR))
        .ok()
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
}
