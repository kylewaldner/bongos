//! The diagram files of a task on disk, read and written with `std::fs` on the background
//! executor: `diagrams/<slug>.canvas` in the task's directory.
//!
//! [`write_edits`] keeps edits made outside: it reads the file just before writing, applies the
//! edits to that fresh parse, writes the result to a hidden temporary file next to the canvas
//! (`.<slug>.canvas.tmp-*`, never an artifact), reads the file again and renames the temporary
//! file over it only when it still holds the bytes the edits were applied to. When the file
//! changed in between, the edits are applied again to the new bytes, up to [`WRITE_RETRIES`]
//! times, and then the write is refused. Without a lock shared with other programs this narrows
//! the window but cannot close it: an outside write that lands in the instant between that last
//! compare and the rename is replaced by the rename. A failed read or write changes nothing on
//! disk. A crash
//! before the rename leaves the old file whole and a stray temporary file that nothing reads; no
//! lock or marker file is ever written.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use bongos_diagram_model::{Diagram, DiagramKind, Published, parse, render};
use bongos_work_model::files::write_atomic_checked;

use super::edit::{DiagramEdit, EditError, apply_all};

/// The directory of a task's diagrams.
pub const DIAGRAMS_DIR: &str = "diagrams";
/// The extension of a diagram file.
pub const EXTENSION: &str = "canvas";
/// How many times a write applies its edits again when the file changed under it.
pub const WRITE_RETRIES: usize = 3;

/// The diagrams directory of the task in `task_dir`.
pub fn diagrams_dir(task_dir: &Path) -> PathBuf {
    task_dir.join(DIAGRAMS_DIR)
}

/// The file of the diagram `slug` of the task in `task_dir`.
pub fn canvas_path(task_dir: &Path, slug: &str) -> PathBuf {
    diagrams_dir(task_dir).join(format!("{slug}.{EXTENSION}"))
}

/// The manifest key of the diagram `slug`: `diagrams/<slug>.canvas`.
pub fn canvas_key(slug: &str) -> String {
    format!("{DIAGRAMS_DIR}/{slug}.{EXTENSION}")
}

/// The suffix of the outline file kept beside a freeform canvas.
pub const OUTLINE_SUFFIX: &str = "outline.md";

/// The outline file of the diagram `slug` of the task in `task_dir`.
pub fn outline_path(task_dir: &Path, slug: &str) -> PathBuf {
    diagrams_dir(task_dir).join(format!("{slug}.{OUTLINE_SUFFIX}"))
}

/// The manifest key of the outline of the diagram `slug`: `diagrams/<slug>.outline.md`.
pub fn outline_key(slug: &str) -> String {
    format!("{DIAGRAMS_DIR}/{slug}.{OUTLINE_SUFFIX}")
}

/// The slug of a diagram file name: `a.canvas` is `a`. `None` for a hidden file (a temporary
/// file of a write) or another extension.
pub fn slug_of(name: &str) -> Option<&str> {
    if name.starts_with('.') {
        return None;
    }
    let slug = name.strip_suffix(EXTENSION)?.strip_suffix('.')?;
    (!slug.is_empty()).then_some(slug)
}

/// One diagram as the list shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct DiagramSummary {
    pub slug: String,
    pub path: PathBuf,
    /// The diagram's title, else its slug.
    pub title: String,
    pub kind: Option<DiagramKind>,
    pub boxes: usize,
    pub modified: Option<SystemTime>,
    /// The publish record the file holds, as written; whether it applies to the task listing it
    /// is for the list to tell.
    pub published: Option<Published>,
    /// Why the file could not be read as a diagram; the other fields then hold what is known.
    pub error: Option<String>,
}

/// The summary of the diagram `slug` read from `bytes`.
pub fn summarize(
    slug: &str,
    path: PathBuf,
    bytes: &[u8],
    modified: Option<SystemTime>,
) -> DiagramSummary {
    let mut summary = DiagramSummary {
        slug: slug.to_string(),
        path,
        title: slug.to_string(),
        kind: None,
        boxes: 0,
        modified,
        published: None,
        error: None,
    };
    match parse_bytes(&summary.path, bytes) {
        Ok(diagram) => {
            if let Some(meta) = &diagram.bongos {
                if let Some(title) = meta.title.as_ref().filter(|title| !title.is_empty()) {
                    summary.title = title.clone();
                }
                summary.kind = meta.kind.clone();
                summary.published = meta.published.clone();
            }
            summary.boxes = diagram.nodes.len();
        }
        Err(error) => summary.error = Some(error),
    }
    summary
}

/// The diagrams of the task in `task_dir`, by slug. A task without a `diagrams` directory has
/// none; nothing is made. Hidden files, other files and directories are left out.
pub fn list(task_dir: &Path) -> io::Result<Vec<DiagramSummary>> {
    let entries = match std::fs::read_dir(diagrams_dir(task_dir)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Some(slug) = slug_of(&name) else {
            continue;
        };
        let path = entry.path();
        let Ok(metadata) = std::fs::metadata(&path) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        found.push(summarize(slug, path, &bytes, metadata.modified().ok()));
    }
    found.sort_by(|a, b| a.slug.cmp(&b.slug));
    Ok(found)
}

/// The bytes of `path`, or `None` when there is no file.
pub fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn parse_bytes(path: &Path, bytes: &[u8]) -> Result<Diagram, String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| format!("{}: the file is not UTF-8 text", path.display()))?;
    parse(&path.to_string_lossy(), text).map_err(|error| error.to_string())
}

/// Reads the diagram at `path`: `None` when there is no file.
pub fn load(path: &Path) -> Result<Option<Diagram>, WriteFailure> {
    let Some(bytes) = read_optional(path).map_err(|error| read_failure(path, error))? else {
        return Ok(None);
    };
    parse_bytes(path, &bytes)
        .map(Some)
        .map_err(WriteFailure::Unreadable)
}

/// Why a write did not happen. Nothing was written in every case.
#[derive(Clone, Debug, PartialEq)]
pub enum WriteFailure {
    /// The file kept changing while the edits were applied.
    Contended,
    /// Reading the file failed.
    Read(String),
    /// Writing the file failed.
    Write(String),
    /// The file on disk is not a diagram, so it is not overwritten.
    Unreadable(String),
    /// The edits do not apply to the file as it is now.
    Edit(EditError),
}

impl fmt::Display for WriteFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WriteFailure::Contended => write!(
                f,
                "The diagram kept changing while bongos tried to write it; the edit is kept"
            ),
            WriteFailure::Read(reason)
            | WriteFailure::Write(reason)
            | WriteFailure::Unreadable(reason) => write!(f, "{reason}"),
            WriteFailure::Edit(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for WriteFailure {}

fn read_failure(path: &Path, error: impl fmt::Display) -> WriteFailure {
    WriteFailure::Read(format!("could not read {}: {error}", path.display()))
}

/// A write that went through.
#[derive(Clone, Debug, PartialEq)]
pub struct Written {
    /// The diagram as it is on disk now.
    pub diagram: Diagram,
    /// How many times the edits were applied: 1 when the file held still.
    pub attempts: usize,
    /// False when the edits changed nothing, so nothing was written.
    pub wrote: bool,
}

/// Marks the compare before the rename that found the file changed.
#[derive(Debug)]
struct Changed;

impl fmt::Display for Changed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the file changed")
    }
}

impl std::error::Error for Changed {}

/// Marks a compare before the rename whose read failed.
#[derive(Debug)]
struct CompareRead(io::Error);

impl fmt::Display for CompareRead {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for CompareRead {}

/// Applies `edits` to the diagram at `path` and writes it; see the module documentation. Makes the
/// diagrams directory when it is missing. `before_compare` runs after each temporary write and
/// before the compare; an error from it fails the write as a crash would, before the rename.
pub fn write_edits(
    path: &Path,
    edits: &[DiagramEdit],
    before_compare: &dyn Fn() -> io::Result<()>,
) -> Result<Written, WriteFailure> {
    let write_failure = |error: io::Error| {
        WriteFailure::Write(format!("could not write {}: {error}", path.display()))
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(write_failure)?;
    }
    for attempt in 1..=WRITE_RETRIES + 1 {
        let fresh = read_optional(path).map_err(|error| read_failure(path, error))?;
        let mut diagram = match &fresh {
            Some(bytes) => parse_bytes(path, bytes).map_err(WriteFailure::Unreadable)?,
            None => Diagram::default(),
        };
        apply_all(&mut diagram, edits).map_err(WriteFailure::Edit)?;
        let bytes = render(&diagram);
        if fresh.as_deref() == Some(bytes.as_bytes()) {
            return Ok(Written {
                diagram,
                attempts: attempt,
                wrote: false,
            });
        }
        let result = write_atomic_checked(path, bytes.as_bytes(), || {
            before_compare()?;
            match read_optional(path) {
                Ok(now) if now == fresh => Ok(()),
                Ok(_) => Err(io::Error::other(Changed)),
                Err(error) => Err(io::Error::other(CompareRead(error))),
            }
        });
        match result {
            Ok(()) => {
                return Ok(Written {
                    diagram,
                    attempts: attempt,
                    wrote: true,
                });
            }
            Err(error) if error.get_ref().is_some_and(|inner| inner.is::<Changed>()) => {}
            Err(error) => {
                if let Some(read) = error
                    .get_ref()
                    .and_then(|inner| inner.downcast_ref::<CompareRead>())
                {
                    return Err(read_failure(path, read));
                }
                return Err(write_failure(error));
            }
        }
    }
    Err(WriteFailure::Contended)
}
