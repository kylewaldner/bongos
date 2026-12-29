//! The paths a remove deletes: the check that a path is safe to delete (absolute, not a symbolic
//! link, not a machine folder, not shared with another project, not holding a kept part or the
//! record file), and the deletion itself, which never follows a symbolic link and never changes
//! the mode of anything outside the tree it removes.

use std::io;
use std::path::{Component, Path, PathBuf};

use crate::remove::{PartKind, Refusal};

/// A path [`check_target`] will not let a remove delete, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Unsafe {
    pub path: PathBuf,
    pub reason: String,
}

impl From<Unsafe> for Refusal {
    fn from(value: Unsafe) -> Self {
        Refusal::Unsafe {
            path: value.path,
            reason: value.reason,
        }
    }
}

/// The paths a remove must leave in place.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Guards {
    /// Folders that are never deleted, nor any folder holding them.
    pub protected: Vec<PathBuf>,
    /// The file that records where each project is.
    pub record_file: PathBuf,
    /// The parts of the project the remove keeps.
    pub kept: Vec<PathBuf>,
}

impl Guards {
    /// The guards of this machine: the home folder and bongos' data and state folders.
    pub fn machine(record_file: PathBuf, kept: Vec<PathBuf>) -> Self {
        Self {
            protected: vec![
                paths::home_dir().clone(),
                paths::data_dir().clone(),
                paths::state_dir().clone(),
            ],
            record_file,
            kept,
        }
    }
}

/// Checks that a remove may delete `path`, the part `kind` of the project. `others` are the
/// parts and folders of the other projects in the record. The check is on paths: a missing path
/// that passes it is fine.
pub(crate) fn check_target(
    path: &Path,
    kind: &PartKind,
    others: &[PathBuf],
    guards: &Guards,
) -> Result<(), Unsafe> {
    let what = label(kind);
    let refuse = |reason: String| Unsafe {
        path: path.to_path_buf(),
        reason,
    };
    if !path.is_absolute() {
        return Err(refuse(format!("the {what} path is relative")));
    }
    if has_dot_component(path) {
        return Err(refuse(format!("the {what} path has a . or .. part")));
    }
    if ends_in_separator(path) {
        return Err(refuse(format!("the {what} path ends in a separator")));
    }
    if std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err(refuse(format!("the {what} is a symbolic link")));
    }
    let resolved = |path: &Path| {
        resolve(path)
            .map_err(|error| refuse(format!("{} cannot be resolved: {error}", path.display())))
    };
    let target = resolved(path)?;
    if target.parent().is_none() {
        return Err(refuse(format!("the {what} is the root folder")));
    }
    for protected in &guards.protected {
        let protected = resolved(protected)?;
        if protected.starts_with(&target) {
            return Err(refuse(format!(
                "the {what} is or holds {}",
                protected.display()
            )));
        }
    }
    for other in others {
        let other = resolved(other)?;
        if other.starts_with(&target) || target.starts_with(&other) {
            return Err(refuse(format!(
                "the {what} overlaps {}, which another project uses",
                other.display()
            )));
        }
    }
    for kept in &guards.kept {
        let kept = resolved(kept)?;
        if kept.starts_with(&target) {
            return Err(refuse(format!(
                "the {what} is or holds {}, which is kept",
                kept.display()
            )));
        }
    }
    if resolved(&guards.record_file)?.starts_with(&target) {
        return Err(refuse(format!("the {what} holds the project record")));
    }
    Ok(())
}

fn label(kind: &PartKind) -> String {
    match kind {
        PartKind::State => "state folder".to_string(),
        PartKind::WorkingCopies => "working copies folder".to_string(),
        PartKind::Repository => "repository".to_string(),
        PartKind::Files => "files folder".to_string(),
        PartKind::Folder => "project folder".to_string(),
        PartKind::Record(source) => format!("record of {source}"),
    }
}

/// Whether `path` has a `.` or `..` part. [`Path::components`] drops a `.` that is not the first
/// part, so the text is read too.
fn has_dot_component(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
        || path
            .as_os_str()
            .as_encoded_bytes()
            .split(|byte| *byte == b'/' || std::path::is_separator(char::from(*byte)))
            .any(|part| part == b"." || part == b"..")
}

/// Whether `path` is `root` or inside it, compared in canonical form (a missing part is judged by
/// its deepest existing ancestor), so a link or another spelling of either path does not hide
/// it. A path that cannot be resolved is not inside.
pub fn is_within(path: &Path, root: &Path) -> bool {
    match (resolve(path), resolve(root)) {
        (Ok(path), Ok(root)) => path.starts_with(root),
        _ => false,
    }
}

/// The canonical form of `path`: when it does not exist, the canonical form of its deepest
/// existing ancestor with the rest appended. [`is_within`] compares these, so a caller judging
/// many paths against the same roots can resolve the roots once.
/// An error other than a missing path is returned, since the path then cannot be judged.
pub fn resolve(path: &Path) -> io::Result<PathBuf> {
    let mut rest = Vec::new();
    let mut current = path;
    loop {
        match current.canonicalize() {
            Ok(canonical) => {
                return Ok(rest
                    .iter()
                    .rev()
                    .fold(canonical, |path, part| path.join(part)));
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) => {}
            Err(error) => return Err(error),
        }
        match (current.parent(), current.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                current = parent;
            }
            _ => return Ok(path.to_path_buf()),
        }
    }
}

/// Whether the text of `path` ends in a separator, which makes the system follow a final link.
fn ends_in_separator(path: &Path) -> bool {
    path.file_name().is_some()
        && path
            .as_os_str()
            .as_encoded_bytes()
            .last()
            .is_some_and(|byte| std::path::is_separator(char::from(*byte)))
}

/// Removes the folder `path` when it is empty, never what is in it. True when it was removed,
/// false when it is missing or not empty.
pub(crate) fn remove_empty_dir(path: &Path) -> io::Result<bool> {
    match std::fs::remove_dir(path) {
        Ok(()) => Ok(true),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// Whether the tree was there to remove.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Outcome {
    Removed,
    #[default]
    Missing,
}

/// What [`remove_tree`] removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TreeRemoval {
    pub outcome: Outcome,
    /// The bytes of the regular files this call removed.
    pub bytes: u64,
    /// The files, links and folders this call removed.
    pub removed_entries: usize,
}

/// A path [`remove_tree`] could not remove, and what it had removed before it stopped.
#[derive(Debug)]
pub(crate) struct TreeError {
    pub path: PathBuf,
    pub source: io::Error,
    pub removed: TreeRemoval,
}

impl std::fmt::Display for TreeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "removing {}: {} ({} entries, {} bytes removed before it)",
            self.path.display(),
            self.source,
            self.removed.removed_entries,
            self.removed.bytes
        )
    }
}

impl std::error::Error for TreeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Removes the tree at `path` without following symbolic links: a link is unlinked and what it
/// points to is left alone, and a `path` that is itself a link removes only the link. Folders in
/// the tree get their owner's read, write and search bits just before their entries are removed;
/// nothing outside the tree changes mode. Entries that vanish on the way (another call removing
/// the same tree) are skipped, so two calls on one tree both succeed, and a tree a failed call
/// left half removed is removed by the next one.
pub(crate) fn remove_tree(path: &Path) -> Result<TreeRemoval, TreeError> {
    let mut removal = TreeRemoval::default();
    let unsafe_shape = if ends_in_separator(path) {
        Some("the path ends in a separator")
    } else if has_dot_component(path) {
        Some("the path has a `.` or `..` part")
    } else if path.file_name().is_none() {
        Some("the path has no final name")
    } else if !path.is_absolute() {
        Some("the path is not absolute")
    } else {
        None
    };
    if let Some(reason) = unsafe_shape {
        return Err(TreeError {
            path: path.to_path_buf(),
            source: io::Error::new(io::ErrorKind::InvalidInput, reason),
            removed: removal,
        });
    }
    match std::fs::symlink_metadata(path) {
        Ok(_) => removal.outcome = Outcome::Removed,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(removal),
        Err(source) => {
            return Err(TreeError {
                path: path.to_path_buf(),
                source,
                removed: removal,
            });
        }
    }
    match remove_entry(path, &mut removal) {
        Ok(()) => Ok(removal),
        Err((path, source)) => Err(TreeError {
            path,
            source,
            removed: removal,
        }),
    }
}

/// How many times a folder is read again when it is still not empty after its entries were
/// removed (an entry another call was removing at the same moment).
const EMPTY_PASSES: usize = 4;

fn remove_entry(path: &Path, removal: &mut TreeRemoval) -> Result<(), (PathBuf, io::Error)> {
    let fail = |source: io::Error| (path.to_path_buf(), source);
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(fail(error)),
    };
    if !metadata.is_dir() {
        let bytes = if metadata.is_file() {
            metadata.len()
        } else {
            0
        };
        make_file_removable(path, &metadata).map_err(fail)?;
        return match std::fs::remove_file(path) {
            Ok(()) => {
                removal.bytes += bytes;
                removal.removed_entries += 1;
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(fail(error)),
        };
    }
    make_dir_removable(path, &metadata).map_err(fail)?;
    let mut pass = 0;
    loop {
        let entries = match std::fs::read_dir(path) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(fail(error)),
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(fail(error)),
            };
            remove_entry(&entry.path(), removal)?;
        }
        match std::fs::remove_dir(path) {
            Ok(()) => {
                removal.removed_entries += 1;
                return Ok(());
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error)
                if error.kind() == io::ErrorKind::DirectoryNotEmpty && pass < EMPTY_PASSES =>
            {
                pass += 1;
            }
            Err(error) => return Err(fail(error)),
        }
    }
}

/// Gives the owner read, write and search on the folder `path`, inside the tree being removed,
/// when it lacks any of them.
#[cfg(unix)]
fn make_dir_removable(path: &Path, metadata: &std::fs::Metadata) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = metadata.permissions().mode();
    if mode & 0o700 == 0o700 {
        return Ok(());
    }
    match std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode | 0o700)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(not(unix))]
fn make_dir_removable(_path: &Path, _metadata: &std::fs::Metadata) -> io::Result<()> {
    Ok(())
}

/// On Unix removing a file depends only on its folder, so nothing is changed.
#[cfg(unix)]
fn make_file_removable(_path: &Path, _metadata: &std::fs::Metadata) -> io::Result<()> {
    Ok(())
}

/// Elsewhere a read-only file cannot be removed: it is made writable first.
#[cfg(not(unix))]
fn make_file_removable(path: &Path, metadata: &std::fs::Metadata) -> io::Result<()> {
    let mut permissions = metadata.permissions();
    if !metadata.is_file() || !permissions.readonly() {
        return Ok(());
    }
    permissions.set_readonly(false);
    match std::fs::set_permissions(path, permissions) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}
