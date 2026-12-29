//! Atomic file writes.

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

/// The mode of the file [`write_atomic_with_options`] leaves behind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileMode {
    /// An existing target keeps its mode; a new file is private (0600).
    #[default]
    KeepOrPrivate,
    /// An existing target keeps its mode; a new file gets 0666 less the umask, what
    /// `File::create` gives.
    KeepOrUmask,
    /// Private (0600) on every write, new or existing.
    AlwaysPrivate,
}

/// How [`write_atomic_with_options`] writes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WriteOptions {
    pub mode: FileMode,
}

/// Replaces `path` with `bytes` so a crash leaves the old file or the new one, never a mix.
///
/// Writes `.<name>.tmp-<pid>-<random>` in the same directory, syncs it, renames it over the
/// target, then syncs the directory. If anything before the rename fails, the target is left
/// untouched and the temporary file is removed. The parent directory must exist, and nothing is
/// created when it does not. The mode is [`FileMode::KeepOrPrivate`].
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_with_options(path, bytes, WriteOptions::default())
}

/// [`write_atomic`] with the mode of the file chosen by `options`.
pub fn write_atomic_with_options(
    path: &Path,
    bytes: &[u8],
    options: WriteOptions,
) -> io::Result<()> {
    write_atomic_inner(path, options, |file| file.write_all(bytes), || Ok(()))
}

/// [`write_atomic`] with `check` run after the temporary file is written and synced and before
/// the rename, for a writer that compares the target with what it read just before replacing it.
/// When `check` fails, the temporary file is removed, the target is left untouched and the error
/// of `check` is returned. The check narrows the window in which an outside write is replaced but
/// does not close it: a write landing between `check` and the rename is still overwritten.
pub fn write_atomic_checked(
    path: &Path,
    bytes: &[u8],
    check: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    write_atomic_checked_with_options(path, bytes, WriteOptions::default(), check)
}

/// [`write_atomic_checked`] with the mode of the file chosen by `options`.
pub fn write_atomic_checked_with_options(
    path: &Path,
    bytes: &[u8],
    options: WriteOptions,
    check: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    write_atomic_inner(path, options, |file| file.write_all(bytes), check)
}

/// [`write_atomic`] with the write step supplied by the caller. This is the seam tests use to
/// inject a write failure.
#[cfg(test)]
pub(crate) fn write_atomic_with(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    write_atomic_inner(path, WriteOptions::default(), write, || Ok(()))
}

fn write_atomic_inner(
    path: &Path,
    options: WriteOptions,
    write: impl FnOnce(&mut File) -> io::Result<()>,
    check: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?
        .to_string_lossy();
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };

    // Dropping the temporary file on an early return removes it.
    let prefix = format!(".{name}.tmp-{}-", std::process::id());
    let mut builder = tempfile::Builder::new();
    builder.prefix(&prefix).rand_bytes(8);
    #[cfg(unix)]
    if options.mode == FileMode::KeepOrUmask {
        use std::os::unix::fs::PermissionsExt as _;
        // Opened with 0666, which the umask then narrows, as `File::create` does.
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    let mut temp = builder.tempfile_in(directory)?;
    write(temp.as_file_mut())?;
    temp.as_file().sync_all()?;
    if options.mode != FileMode::AlwaysPrivate
        && let Ok(metadata) = std::fs::symlink_metadata(path)
        && metadata.file_type().is_file()
    {
        // The temporary file has its own mode; keep the mode a regular target already had. A
        // symlink is replaced by the rename, so the mode of what it points at is not copied.
        temp.as_file().set_permissions(metadata.permissions())?;
    }
    check()?;
    temp.persist(path).map_err(|error| error.error)?;
    File::open(directory)?.sync_all()
}

/// Creates `path` holding `bytes` unless anything (a symlink too) is already there, so a reader
/// never sees a partial file and exactly one of several concurrent callers creates it.
///
/// Writes and syncs a temporary file next to `path`, then hard-links it to `path`, which fails
/// when `path` exists. Returns whether this call created `path`; when it did not, `path` is
/// untouched. The file's mode is 0666 less the umask, as `File::create` gives. The parent
/// directory must exist, and nothing is created when it does not. Needs a file system with hard
/// links.
pub fn create_atomic(path: &Path, bytes: &[u8]) -> io::Result<bool> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?
        .to_string_lossy();
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let prefix = format!(".{name}.tmp-{}-", std::process::id());
    let mut builder = tempfile::Builder::new();
    builder.prefix(&prefix).rand_bytes(8);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    // Dropping the temporary file removes its name; the link keeps the content.
    let mut temp = builder.tempfile_in(directory)?;
    temp.as_file_mut().write_all(bytes)?;
    temp.as_file().sync_all()?;
    match std::fs::hard_link(temp.path(), path) {
        Ok(()) => {
            File::open(directory)?.sync_all()?;
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error),
    }
}

/// Creates `path` with `content`, and its parent directory, unless `path` already exists.
///
/// Returns whether the file was written.
pub fn write_if_absent(path: &Path, content: &str) -> io::Result<bool> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(mut file) => {
            file.write_all(content.as_bytes())?;
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error),
    }
}
