//! Writing notes: creating a text note, adding a link record, renaming a note's title and
//! choosing the default note. Every write goes through a temporary file in the same folder, so a
//! crash leaves the old file or the new one, never a mix, and a new file is never published over
//! an existing one.
//!
//! Trashing, renaming and moving a note carry its sidecars (`.<name>.<suffix>`) along. The note
//! moves first, its sidecars next and the default pointer last; every target name is reserved by
//! creating it new, so no move ever replaces an existing file. No locks are taken. A move across
//! devices copies the file, reads the copy back and checks its SHA-256 digest against the
//! source's, gives it the source's modified time, and only then removes the source.
//!
//! [`create_named_note`] and [`copy_note_as`] publish a note under a name the user chose, new
//! only: a name already taken (ignoring case, see [`taken_note_names`]) is refused, never
//! overwritten. A copy is verified by digest and keeps the source's modified time; the source is
//! never written.

use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use bongos_scratch_model::{same_name, validate_note_name};
use bongos_work_model::files::write_atomic;
use bongos_work_model::layout::{LINK_SUFFIX, NOTES_DIR, NOTES_MANIFEST, TRASH_DIR};
use bongos_work_model::notes::{NotesManifest, default_note};
use bongos_work_model::slug::MAX_SLUG_LEN;
use sha2::{Digest, Sha256};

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

/// Creates the note `<dir>/notes/<name>.md` holding `text` and returns its path. `<dir>/notes/`
/// is created when missing; this call never picks a default name and never sets the default (a
/// note the caller names `project` is theirs to name). Fails with `InvalidInput` for an invalid name and `AlreadyExists` when the name is
/// taken, ignoring case, by a note or a link record. A failed write leaves no file behind. When
/// `mtime` is given the note gets it as its modified time.
pub fn create_named_note(
    dir: &Path,
    name: &str,
    text: &str,
    mtime: Option<SystemTime>,
) -> io::Result<PathBuf> {
    check_note_name(name)?;
    let notes = dir.join(NOTES_DIR);
    fs::create_dir_all(&notes)?;
    check_name_free(&notes, name)?;
    let path = notes.join(format!("{name}.md"));
    publish_new(&path, text.as_bytes())?;
    if let Some(mtime) = mtime {
        if let Err(error) = set_modified(&path, mtime) {
            fs::remove_file(&path).ok();
            return Err(error);
        }
    }
    Ok(path)
}

/// The names (without `.md` or `.link.toml`) of the notes and link records directly in
/// `<dir>/notes/`; hidden files, folders and the trash are skipped. A missing notes folder takes
/// nothing. Meant for advisory checks with [`same_name`].
pub fn taken_note_names(dir: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(dir.join(NOTES_DIR)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        if file_name.starts_with('.') {
            continue;
        }
        let stem = file_name
            .strip_suffix(LINK_SUFFIX)
            .or_else(|| file_name.strip_suffix(".md"));
        if let Some(stem) = stem.filter(|stem| !stem.is_empty()) {
            names.push(stem.to_string());
        }
    }
    names.sort();
    Ok(names)
}

/// Copies the note `<src_dir>/notes/<rel>` to `<dst_dir>/notes/<name>.md` (`<name>.link.toml`
/// for a link record) and returns the copy's path. The source is only read. The copy is
/// published new only, as [`create_named_note`], read back and checked against the source's
/// SHA-256 digest (a mismatch removes it), and given the source's modified time. Sidecars are
/// not copied.
pub fn copy_note_as(src_dir: &Path, rel: &str, dst_dir: &Path, name: &str) -> io::Result<PathBuf> {
    copy_note_as_with(src_dir, rel, dst_dir, name, &|path| fs::read(path))
}

/// [`copy_note_as`] with the read-back of the copy, which its digest is checked on, given by the
/// caller.
pub fn copy_note_as_with(
    src_dir: &Path,
    rel: &str,
    dst_dir: &Path,
    name: &str,
    readback: &dyn Fn(&Path) -> io::Result<Vec<u8>>,
) -> io::Result<PathBuf> {
    let source = note_path(&src_dir.join(NOTES_DIR), rel)?;
    check_note_name(name)?;
    let suffix = if file_name_of(&source)?.ends_with(LINK_SUFFIX) {
        LINK_SUFFIX
    } else {
        ".md"
    };
    let bytes = fs::read(&source)?;
    let mtime = fs::metadata(&source)?.modified()?;
    let notes = dst_dir.join(NOTES_DIR);
    fs::create_dir_all(&notes)?;
    check_name_free(&notes, name)?;
    let target = notes.join(format!("{name}{suffix}"));
    publish_new(&target, &bytes)?;
    let finished =
        verify_copy(&target, &digest(&bytes), readback).and_then(|()| set_modified(&target, mtime));
    if let Err(error) = finished {
        fs::remove_file(&target).ok();
        return Err(error);
    }
    Ok(target)
}

fn check_note_name(name: &str) -> io::Result<()> {
    validate_note_name(name).map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
}

/// Fails with `AlreadyExists` when `name` is taken in `notes`, ignoring case, by a note or a link
/// record.
fn check_name_free(notes: &Path, name: &str) -> io::Result<()> {
    let dir = parent_of(notes)?;
    let taken = taken_note_names(dir)?
        .iter()
        .any(|taken| same_name(taken, name))
        || notes
            .join(format!("{name}{LINK_SUFFIX}"))
            .symlink_metadata()
            .is_ok();
    if taken {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("a note named {name} already exists"),
        ));
    }
    Ok(())
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Reads `target` back with `readback` and fails with `InvalidData` when its digest is not
/// `expected`.
fn verify_copy(
    target: &Path,
    expected: &[u8; 32],
    readback: &dyn Fn(&Path) -> io::Result<Vec<u8>>,
) -> io::Result<()> {
    if digest(&readback(target)?) != *expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("the copy at {} differs from its source", target.display()),
        ));
    }
    Ok(())
}

/// Sets the modified time of the file at `path` and syncs it.
fn set_modified(path: &Path, mtime: SystemTime) -> io::Result<()> {
    let file = fs::File::open(path)?;
    file.set_times(fs::FileTimes::new().set_modified(mtime))?;
    file.sync_all()
}

/// Replaces the title of the link record at `path` with `title`, only while it still equals the
/// record's url (the title a link gets when none was given). Returns whether it was replaced.
pub fn replace_url_title(path: &Path, title: &str) -> io::Result<bool> {
    let text = fs::read_to_string(path)?;
    let mut link = NoteLink::parse(&text)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if link.title != link.url {
        return Ok(false);
    }
    link.title = clean_title(title);
    link.set_title_pending(false);
    let text = link
        .to_toml_string()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    write_atomic(path, text.as_bytes())?;
    Ok(true)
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

/// Moves the note `<dir>/notes/<rel>` and its sidecars into `<dir>/notes/.trash/` (created on
/// demand) and returns its new path. The trashed name is the note's name, or `<name>-2<ext>`,
/// `-3`, ... when that is taken; the name is reserved with a newly created file, so an earlier
/// trashed note is never overwritten. A link record is moved like any other note. When the note
/// was the default, the default is cleared after the move.
pub fn trash(dir: &Path, rel: &str) -> io::Result<PathBuf> {
    let notes = dir.join(NOTES_DIR);
    let source = note_path(&notes, rel)?;
    let name = file_name_of(&source)?;
    let was_default = is_default(dir, &source)?;
    let sidecars = sidecars_of(parent_of(&source)?, &name)?;
    let trash = notes.join(TRASH_DIR);
    fs::create_dir_all(&trash)?;
    let (base, suffix) = split_name(&name);
    let (target, target_name) = reserve_unique(&trash, base, suffix, &[])?;
    move_reserved(&source, &target, &std_rename)?;
    let sidecar_error = carry_sidecars(&sidecars, &trash, &target_name, &std_rename);
    if was_default {
        set_default(dir, None)?;
    }
    sidecar_error.map_or(Ok(target), Err)
}

/// Renames the note `<dir>/notes/<rel>` to `new_name` in the same folder, with its sidecars, and
/// returns its new path. `new_name` must be a plain visible file name that keeps the note's
/// suffix (`.md` or `.link.toml`). Fails without changing anything when the name is taken. When
/// the note was the default, the default follows it after the move.
pub fn rename_file(dir: &Path, rel: &str, new_name: &str) -> io::Result<PathBuf> {
    let notes = dir.join(NOTES_DIR);
    let source = note_path(&notes, rel)?;
    let name = file_name_of(&source)?;
    check_new_name(&name, new_name)?;
    let folder = parent_of(&source)?;
    let was_default = is_default(dir, &source)?;
    let sidecars = sidecars_of(folder, &name)?;
    if !sidecars_of(folder, new_name)?.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("sidecar files of {new_name} already exist"),
        ));
    }
    let target = folder.join(new_name);
    reserve(&target)?;
    move_reserved(&source, &target, &std_rename)?;
    let sidecar_error = carry_sidecars(&sidecars, folder, new_name, &std_rename);
    if was_default {
        let relative = match rel.rsplit_once('/') {
            Some((parent, _)) => format!("{parent}/{new_name}"),
            None => new_name.to_string(),
        };
        set_default(dir, Some(&relative))?;
    }
    sidecar_error.map_or(Ok(target), Err)
}

/// Moves the note `<src_dir>/notes/<rel>` and its sidecars to `<dst_dir>/notes/` (created on
/// demand) and returns its new path. See [`move_note_with`].
pub fn move_note(
    src_dir: &Path,
    rel: &str,
    dst_dir: &Path,
    taken_keys: &[String],
) -> io::Result<PathBuf> {
    move_note_with(src_dir, rel, dst_dir, taken_keys, &std_rename)
}

fn std_rename(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

/// [`move_note`] with the rename step given by the caller. The target name is the note's name
/// made unique against the target folder, its trash and `taken_keys`, reserved with a newly
/// created file so two moves never overwrite each other. When `rename` fails with
/// [`io::ErrorKind::CrossesDevices`] the note is copied, the copy synced, and only then the source
/// removed; a failed copy leaves the source and removes the partial copy, and a failed removal
/// leaves both copies and reports the error. When the note was the source's default, the source's
/// default is cleared after the move.
pub fn move_note_with(
    src_dir: &Path,
    rel: &str,
    dst_dir: &Path,
    taken_keys: &[String],
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let source = note_path(&src_dir.join(NOTES_DIR), rel)?;
    let name = file_name_of(&source)?;
    let was_default = is_default(src_dir, &source)?;
    let sidecars = sidecars_of(parent_of(&source)?, &name)?;
    let dst_notes = dst_dir.join(NOTES_DIR);
    fs::create_dir_all(&dst_notes)?;
    let (base, suffix) = split_name(&name);
    let (target, target_name) = reserve_unique(&dst_notes, base, suffix, taken_keys)?;
    finish_move(
        src_dir,
        &source,
        was_default,
        &sidecars,
        &target,
        &target_name,
        rename,
        &|path| fs::read(path),
    )
}

/// The name the note `<notes>/<rel>` would take in `<dst_dir>/notes/` by [`move_note`]'s rules:
/// its file name, made unique against the target folder, its trash, the names with sidecars left
/// there, and `taken_keys`. A missing target folder takes nothing.
pub fn move_target_name(dst_dir: &Path, rel: &str, taken_keys: &[String]) -> io::Result<String> {
    let name = file_name_of(Path::new(rel))?;
    let dst_notes = dst_dir.join(NOTES_DIR);
    let (base, suffix) = split_name(&name);
    let mut taken = taken_keys.to_vec();
    loop {
        let candidate = unique_name(&dst_notes, base, suffix, &taken);
        let has_sidecars = match sidecars_of(&dst_notes, &candidate) {
            Ok(sidecars) => !sidecars.is_empty(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error),
        };
        if !has_sidecars {
            return Ok(candidate);
        }
        taken.push(candidate);
    }
}

/// Moves the note `<src_dir>/notes/<rel>` and its sidecars to `<dst_dir>/notes/<target_name>`,
/// a name chosen beforehand (by [`move_target_name`]), and returns its new path. Fails without
/// moving anything when that name, or a sidecar of it, is taken by the time of the move, so the
/// note never lands under a name other than the one chosen. Otherwise as [`move_note`].
pub fn move_note_as(
    src_dir: &Path,
    rel: &str,
    dst_dir: &Path,
    target_name: &str,
) -> io::Result<PathBuf> {
    move_note_as_with(src_dir, rel, dst_dir, target_name, &std_rename)
}

/// [`move_note_as`] with the rename step given by the caller, as [`move_note_with`].
pub fn move_note_as_with(
    src_dir: &Path,
    rel: &str,
    dst_dir: &Path,
    target_name: &str,
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    move_note_as_checked_with(src_dir, rel, dst_dir, target_name, rename, &|path| {
        fs::read(path)
    })
}

/// [`move_note_as_with`] with the read-back of a cross-device copy of the note, which its digest
/// is checked on before the source is removed, given by the caller too.
pub fn move_note_as_checked_with(
    src_dir: &Path,
    rel: &str,
    dst_dir: &Path,
    target_name: &str,
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
    readback: &dyn Fn(&Path) -> io::Result<Vec<u8>>,
) -> io::Result<PathBuf> {
    let source = note_path(&src_dir.join(NOTES_DIR), rel)?;
    let name = file_name_of(&source)?;
    check_new_name(&name, target_name)?;
    let was_default = is_default(src_dir, &source)?;
    let sidecars = sidecars_of(parent_of(&source)?, &name)?;
    let dst_notes = dst_dir.join(NOTES_DIR);
    fs::create_dir_all(&dst_notes)?;
    if !sidecars_of(&dst_notes, target_name)?.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("sidecar files of {target_name} already exist"),
        ));
    }
    let target = dst_notes.join(target_name);
    reserve(&target)?;
    finish_move(
        src_dir,
        &source,
        was_default,
        &sidecars,
        &target,
        target_name,
        rename,
        readback,
    )
}

/// Moves `source` onto the reserved `target` (a cross-device copy read back with `readback`),
/// carries its sidecars, then clears the source's default when it was the moved note.
fn finish_move(
    src_dir: &Path,
    source: &Path,
    was_default: bool,
    sidecars: &[(PathBuf, String)],
    target: &Path,
    target_name: &str,
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
    readback: &dyn Fn(&Path) -> io::Result<Vec<u8>>,
) -> io::Result<PathBuf> {
    move_reserved_with(source, target, rename, readback)?;
    let folder = parent_of(target)?;
    let sidecar_error = carry_sidecars(sidecars, folder, target_name, rename);
    if was_default {
        set_default(src_dir, None)?;
    }
    sidecar_error.map_or(Ok(target.to_path_buf()), Err)
}

/// `<notes>/<rel>` after checking that `rel` is a relative path of visible names naming
/// something other than a folder.
fn note_path(notes: &Path, rel: &str) -> io::Result<PathBuf> {
    let relative = Path::new(rel);
    let plain = !rel.is_empty()
        && relative.components().all(|component| {
            matches!(component, Component::Normal(name) if !name.as_encoded_bytes().starts_with(b"."))
        });
    if !plain {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a note path: {rel}"),
        ));
    }
    let path = notes.join(relative);
    if path.symlink_metadata()?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a note file: {rel}"),
        ));
    }
    Ok(path)
}

fn file_name_of(path: &Path) -> io::Result<String> {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))
}

fn parent_of(path: &Path) -> io::Result<&Path> {
    path.parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent"))
}

/// Whether `source` is the default note of `dir`. When it is, the manifest must be readable, so
/// the default can be updated after the move; otherwise this fails before anything moves.
fn is_default(dir: &Path, source: &Path) -> io::Result<bool> {
    let is_default = default_note(dir).is_some_and(|path| path == source);
    if is_default {
        read_manifest(dir)?;
    }
    Ok(is_default)
}

/// `new_name` must be a visible plain file name keeping the suffix of `old_name`.
fn check_new_name(old_name: &str, new_name: &str) -> io::Result<()> {
    let invalid = |reason: &str| {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid note name {new_name:?}: {reason}"),
        ))
    };
    if new_name.is_empty() || new_name.contains(['/', '\\', '\0']) {
        return invalid("not a plain file name");
    }
    if new_name.starts_with('.') {
        return invalid("hidden names are not notes");
    }
    for suffix in [LINK_SUFFIX, ".md"] {
        if old_name.ends_with(suffix) {
            if new_name.len() <= suffix.len() || !new_name.ends_with(suffix) {
                return invalid(&format!("must end with {suffix}"));
            }
            break;
        }
    }
    Ok(())
}

/// Splits a note name into its base and suffix: `.link.toml` for a link record, else the last
/// extension.
fn split_name(name: &str) -> (&str, &str) {
    if let Some(base) = name.strip_suffix(LINK_SUFFIX) {
        if !base.is_empty() {
            return (base, LINK_SUFFIX);
        }
    }
    match name.rfind('.') {
        Some(index) if index > 0 => name.split_at(index),
        _ => (name, ""),
    }
}

/// The sidecars of the note `name` in `folder`: the hidden files named `.<name>.<suffix>`, as
/// (path, suffix). A file in flight (`.<name>.tmp-...`) is not a sidecar, nor is a name that
/// belongs to a longer note name (`.<name>.x.md.<suffix>` is a sidecar of `<name>.x.md`).
fn sidecars_of(folder: &Path, name: &str) -> io::Result<Vec<(PathBuf, String)>> {
    let prefix = format!(".{name}.");
    let mut sidecars = Vec::new();
    for item in fs::read_dir(folder)?.flatten() {
        let file_name = item.file_name();
        let Some(suffix) = file_name
            .to_str()
            .and_then(|text| text.strip_prefix(&prefix))
        else {
            continue;
        };
        if suffix.is_empty() || suffix.starts_with("tmp-") {
            continue;
        }
        let longer_owner = suffix.match_indices('.').any(|(index, _)| {
            let owner = format!("{name}.{}", &suffix[..index]);
            owner.ends_with(".md") || owner.ends_with(LINK_SUFFIX)
        });
        if longer_owner {
            continue;
        }
        if item.file_type().is_ok_and(|kind| kind.is_file()) {
            sidecars.push((item.path(), suffix.to_string()));
        }
    }
    sidecars.sort();
    Ok(sidecars)
}

/// Reserves `path` by creating it empty; fails with `AlreadyExists` when it exists.
fn reserve(path: &Path) -> io::Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map(drop)
}

/// Picks the name `<base><suffix>` made unique by [`unique_name`] in `folder`, also skipping
/// names with sidecars left in `folder`, and reserves it. Returns its path and name.
fn reserve_unique(
    folder: &Path,
    base: &str,
    suffix: &str,
    taken_keys: &[String],
) -> io::Result<(PathBuf, String)> {
    let mut taken = taken_keys.to_vec();
    loop {
        let name = unique_name(folder, base, suffix, &taken);
        if sidecars_of(folder, &name)?.is_empty() {
            let path = folder.join(&name);
            match reserve(&path) {
                Ok(()) => return Ok((path, name)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        taken.push(name);
    }
}

/// Moves `source` onto `target`, a file this call reserved. On a failure the source is left in
/// place and the reservation removed; across devices the source is copied, the copy synced, read
/// back and checked against the source's SHA-256 digest, given the source's modified time, and
/// only then the source removed. A copy that differs is removed and the source kept. A failed
/// removal leaves both copies and is reported. A source that changed (modified time or size)
/// between the start of the move and the end of the copy is someone else's write in progress:
/// both copies are kept and the move is reported failed.
fn move_reserved(
    source: &Path,
    target: &Path,
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    move_reserved_with(source, target, rename, &|path| fs::read(path))
}

/// [`move_reserved`] with the read-back of a cross-device copy given by the caller.
pub(crate) fn move_reserved_with(
    source: &Path,
    target: &Path,
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
    readback: &dyn Fn(&Path) -> io::Result<Vec<u8>>,
) -> io::Result<()> {
    // Read before the rename, so any write after the move began is seen; an unreadable stamp
    // never matches, which keeps both copies.
    let stamp = file_stamp(source).ok();
    match rename(source, target) {
        Ok(()) => {
            sync_parent(target).ok();
            sync_parent(source).ok();
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            let copied = fs::read(source).and_then(|bytes| {
                copy_synced(source, target)?;
                Ok(digest(&bytes))
            });
            let expected = match copied {
                Ok(expected) => expected,
                Err(error) => {
                    fs::remove_file(target).ok();
                    return Err(error);
                }
            };
            let Some((mtime, _)) = stamp.filter(|_| file_stamp(source).ok() == stamp) else {
                return Err(io::Error::other(format!(
                    "{} changed while it was copied to {}; both copies are kept",
                    source.display(),
                    target.display()
                )));
            };
            let verified =
                verify_copy(target, &expected, readback).and_then(|()| set_modified(target, mtime));
            if let Err(error) = verified {
                fs::remove_file(target).ok();
                return Err(error);
            }
            fs::remove_file(source)?;
            sync_parent(source).ok();
            Ok(())
        }
        Err(error) => {
            // Keep the target when the source is gone after an unexpected error: it may hold the
            // only copy.
            if error.kind() == io::ErrorKind::NotFound || source.symlink_metadata().is_ok() {
                fs::remove_file(target).ok();
            }
            Err(error)
        }
    }
}

/// The modified time and size of the file at `path`.
fn file_stamp(path: &Path) -> io::Result<(std::time::SystemTime, u64)> {
    let metadata = fs::metadata(path)?;
    Ok((metadata.modified()?, metadata.len()))
}

fn copy_synced(source: &Path, target: &Path) -> io::Result<()> {
    fs::copy(source, target)?;
    fs::File::open(target)?.sync_all()?;
    sync_parent(target)
}

fn sync_parent(path: &Path) -> io::Result<()> {
    fs::File::open(parent_of(path)?)?.sync_all()
}

/// Moves each sidecar to `.<target_name>.<suffix>` in `folder`. A sidecar that is gone is
/// skipped; the others are still moved after a failure, and the first error is returned.
fn carry_sidecars(
    sidecars: &[(PathBuf, String)],
    folder: &Path,
    target_name: &str,
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> Option<io::Error> {
    let mut first_error = None;
    for (source, suffix) in sidecars {
        let target = folder.join(format!(".{target_name}.{suffix}"));
        let result = reserve(&target).and_then(|()| move_reserved(source, &target, rename));
        match result {
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    && source.symlink_metadata().is_err() => {}
            Err(error) => {
                first_error.get_or_insert(error);
            }
            Ok(()) => {}
        }
    }
    first_error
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
