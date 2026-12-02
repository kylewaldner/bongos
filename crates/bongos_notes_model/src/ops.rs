//! Writing notes: creating a text note, adding a link record, renaming a note's title and
//! choosing the default note. Every write goes through a temporary file in the same folder, so a
//! crash leaves the old file or the new one, never a mix, and a new file is never published over
//! an existing one.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use bongos_work_model::files::write_atomic;
use bongos_work_model::layout::{LINK_SUFFIX, NOTES_DIR, NOTES_MANIFEST, TRASH_DIR};
use bongos_work_model::notes::NotesManifest;
use bongos_work_model::slug::MAX_SLUG_LEN;

use crate::link::NoteLink;
use crate::scan::scan;

/// How many bytes of a note are searched for its title heading.
const TITLE_WINDOW: usize = 64 * 1024;

/// Creates a text note titled `title` in `<dir>/notes/` and returns its path. The file is named
/// after the title, made unique against the notes folder, the trash and `taken_keys`. The first
/// text note of the scope is named `task.md` (`project.md` when `is_project`) and recorded as the
/// default. Fails, leaving any existing file alone, if the name is taken by the time of the write.
pub fn create_note(
    dir: &Path,
    title: &str,
    taken_keys: &[String],
    is_project: bool,
) -> io::Result<PathBuf> {
    let notes = dir.join(NOTES_DIR);
    fs::create_dir_all(&notes)?;
    let is_first = !scan(dir)
        .entries
        .iter()
        .any(|entry| entry.path.ends_with(".md"));
    if is_first {
        // Fail before publishing anything when the manifest cannot be updated afterwards.
        read_manifest(dir)?;
    }
    let title = clean_title(title);
    let name = if is_first {
        let base = if is_project { "project" } else { "task" };
        unique_name(&notes, base, ".md", taken_keys)
    } else {
        unique_name(&notes, &slug(&title), ".md", taken_keys)
    };
    let path = notes.join(&name);
    publish_new(&path, format!("# {title}\n\n").as_bytes())?;
    if is_first {
        set_default(dir, Some(&name))?;
    }
    Ok(path)
}

/// Writes `link` as a `*.link.toml` record in `<dir>/notes/` and returns its path. The name comes
/// from the link's title by the same rules as [`create_note`].
pub fn add_link(dir: &Path, link: &NoteLink, taken_keys: &[String]) -> io::Result<PathBuf> {
    let notes = dir.join(NOTES_DIR);
    fs::create_dir_all(&notes)?;
    let text = link
        .to_toml_string()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let name = unique_name(&notes, &slug(&link.title), LINK_SUFFIX, taken_keys);
    let path = notes.join(name);
    publish_new(&path, text.as_bytes())?;
    Ok(path)
}

/// Sets the title of the note at `path`: only the first ATX heading line (the one the title is
/// read from) is rewritten, keeping its `#` level; the rest of the file is kept byte for byte.
/// A note with no heading gets `# <title>` and a blank line at the top.
pub fn rename_title(path: &Path, title: &str) -> io::Result<()> {
    let title = clean_title(title);
    let bytes = fs::read(path)?;
    let window = &bytes[..bytes.len().min(TITLE_WINDOW)];
    let valid = match std::str::from_utf8(window) {
        Ok(text) => text,
        Err(error) => std::str::from_utf8(&window[..error.valid_up_to()]).unwrap_or(""),
    };

    let mut output = Vec::with_capacity(bytes.len() + title.len() + 4);
    match find_heading(valid) {
        Some((start, end, hashes_start, hashes_end)) => {
            // A heading line cut by the end of the window runs on to the next newline.
            let end = if end == valid.len() && !valid.ends_with('\n') {
                bytes[end..]
                    .iter()
                    .position(|&byte| byte == b'\n')
                    .map_or(bytes.len(), |offset| end + offset + 1)
            } else {
                end
            };
            let line = &bytes[start..end];
            let content_len = line
                .iter()
                .rposition(|&byte| byte != b'\n' && byte != b'\r')
                .map_or(0, |index| index + 1);
            let ending = &line[content_len..];
            output.extend_from_slice(&bytes[..start]);
            output.extend_from_slice(&bytes[hashes_start..hashes_end]);
            output.push(b' ');
            output.extend_from_slice(title.as_bytes());
            output.extend_from_slice(ending);
            output.extend_from_slice(&bytes[end..]);
        }
        None => {
            output.extend_from_slice(format!("# {title}\n\n").as_bytes());
            output.extend_from_slice(&bytes);
        }
    }
    write_atomic(path, &output)
}

/// Writes `<dir>/notes/.notes.toml` with `default` set to `relative`, or to `""` (no default) for
/// `None`. Unknown keys of an existing manifest are kept.
pub fn set_default(dir: &Path, relative: Option<&str>) -> io::Result<()> {
    let notes = dir.join(NOTES_DIR);
    fs::create_dir_all(&notes)?;
    let mut manifest = read_manifest(dir)?;
    manifest.default = Some(relative.unwrap_or("").to_string());
    let text = manifest
        .to_toml_string()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    write_atomic(&notes.join(NOTES_MANIFEST), text.as_bytes())
}

/// Reads the manifest of `dir`: defaults when the file does not exist, an error when it cannot be
/// read or parsed, so a file the user wrote is never replaced by defaults.
fn read_manifest(dir: &Path) -> io::Result<NotesManifest> {
    match fs::read_to_string(dir.join(NOTES_DIR).join(NOTES_MANIFEST)) {
        Ok(text) => NotesManifest::parse(&text)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(NotesManifest::default()),
        Err(error) => Err(error),
    }
}

/// The byte range of the first ATX heading line of `text` (start, end including its line ending)
/// and of its leading spaces plus `#` marks, by the rules of `note_title`.
fn find_heading(text: &str) -> Option<(usize, usize, usize, usize)> {
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let end = start + line.len();
        let body = line.trim_end_matches(['\n', '\r']);
        let trimmed = body.trim_start_matches(' ');
        let hashes = trimmed.bytes().take_while(|&byte| byte == b'#').count();
        if (1..=6).contains(&hashes) {
            let rest = &trimmed[hashes..];
            if rest.is_empty() || rest.starts_with(' ') {
                let marks_end = start + (body.len() - trimmed.len()) + hashes;
                return Some((start, end, start, marks_end));
            }
        }
        start = end;
    }
    None
}

fn clean_title(title: &str) -> String {
    title
        .split(['\n', '\r'])
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

fn slug(title: &str) -> String {
    let mut slug = String::new();
    for character in title.chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.truncate(MAX_SLUG_LEN);
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "note".to_string()
    } else {
        slug
    }
}

/// `<base><suffix>`, else `<base>-2<suffix>`, `-3`, ... the first name that is not in the notes
/// folder, the trash or `taken_keys`.
fn unique_name(notes: &Path, base: &str, suffix: &str, taken_keys: &[String]) -> String {
    let taken = |name: &str| {
        notes.join(name).symlink_metadata().is_ok()
            || notes.join(TRASH_DIR).join(name).symlink_metadata().is_ok()
            || taken_keys.iter().any(|key| key == name)
    };
    let first = format!("{base}{suffix}");
    if !taken(&first) {
        return first;
    }
    (2..)
        .map(|n| format!("{base}-{n}{suffix}"))
        .find(|name| !taken(name))
        .unwrap_or(first)
}

/// Writes `bytes` to a temporary file next to `path`, syncs it, then publishes it under `path`
/// with a hard link, which fails when `path` exists, so an existing file is never replaced.
fn publish_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent"))?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?
        .to_string_lossy();
    let mut temp = tempfile::Builder::new()
        .prefix(&format!(".{name}.tmp-{}-", std::process::id()))
        .rand_bytes(8)
        .tempfile_in(directory)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    fs::hard_link(temp.path(), path)?;
    drop(temp);
    fs::File::open(directory)?.sync_all()
}
