//! The disk side of a save: the buffer text from a snapshot, and the project note write with its
//! cleanup. Everything here runs on a background task.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use language::BufferSnapshot;
use text::LineEnding;

/// Writes a new project note `<dir>/notes/<name>.md` holding `text`, never over an existing file.
pub(crate) type ProjectWriter =
    Arc<dyn Fn(&Path, &str, &str) -> io::Result<PathBuf> + Send + Sync + 'static>;

/// The project note write: publishes the note as a new file through the notes store, which makes
/// the notes folder when it is missing (a quick project's first note).
pub(crate) fn create_project_note(dir: &Path, name: &str, text: &str) -> io::Result<PathBuf> {
    bongos_notes_model::ops::create_named_note(dir, name, text, None)
}

/// The text of the buffer as it would be written to a file.
pub(crate) fn text_of(snapshot: &BufferSnapshot) -> String {
    let text = snapshot.text();
    match snapshot.line_ending() {
        LineEnding::Unix => text,
        ending => text.replace('\n', ending.as_str()),
    }
}

/// Writes the project note `<notes>/<name>.md` (`notes` being the project's notes folder) with
/// `write`. When the write fails, an empty file left under the note's name that was not there
/// before is a reservation of this write, and is removed, so a failed save leaves no empty note
/// behind. A file that was already there is never touched.
pub(crate) fn write_project_note(
    notes: &Path,
    name: &str,
    text: &str,
    write: &ProjectWriter,
) -> io::Result<PathBuf> {
    let path = notes.join(format!("{name}.md"));
    let existed = fs::symlink_metadata(&path).is_ok();
    let dir = notes.parent().unwrap_or(notes);
    let result = write(dir, name, text);
    if let Err(error) = &result
        && !existed
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        remove_empty(&path);
    }
    result
}

fn remove_empty(path: &Path) {
    let empty = fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() == 0);
    if empty && let Err(error) = fs::remove_file(path) {
        log::warn!(
            "save flow: removing the empty note {} failed: {error}",
            path.display()
        );
    }
}
