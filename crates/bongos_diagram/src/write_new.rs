//! Writing a file that must not already exist, without a window in which another writer's file is
//! replaced.
//!
//! A plain `exists` check followed by a write loses data when two writers race: both see no file and
//! the second write replaces the first. Renaming a temporary file onto the target has the same flaw,
//! since a rename replaces. Linking the temporary file to the target does not: `hard_link` fails
//! with `AlreadyExists` when the target exists, and when it succeeds the target appears already
//! complete, never half written.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Raw OS error numbers that mean "this filesystem cannot make a hard link" (as opposed to "the
/// target exists" or a real failure). std maps most of them to `ErrorKind::Other` or
/// `PermissionDenied`, so they are compared by number.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const EPERM: i32 = 1;
#[cfg(any(target_os = "linux", target_os = "macos"))]
const EXDEV: i32 = 18;
#[cfg(target_os = "linux")]
const ENOTSUP: i32 = 95;
#[cfg(target_os = "macos")]
const ENOTSUP: i32 = 45;

/// Makes a counter value unique within the process, so two calls (or two threads) never share a
/// temporary file name.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Writes `bytes` to `path`, which must not exist, and never replaces an existing file.
///
/// Returns `AlreadyExists` when `path` exists, leaving it untouched. The bytes go to a synced
/// temporary file in the same directory first and the file is then hard linked to `path`, so a
/// reader sees the whole file or none and two racing writers cannot both succeed. The temporary
/// file is removed on every path and the directory is synced, both best effort once the target
/// exists. The parent directory must exist.
///
/// Where the filesystem cannot hard link (`EPERM`, `ENOTSUP`, `EXDEV`, `Unsupported`), the file is
/// created with `create_new` instead and written in place. That still refuses to replace an
/// existing file, but a crash during the write can leave a short file at `path`; a write error is
/// cleaned up by removing the file.
pub fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_new_with(path, bytes, |temp, target| std::fs::hard_link(temp, target))
}

/// [`write_new`] with the link step supplied by the caller. This is the seam tests use to inject a
/// link failure.
pub(crate) fn write_new_with(
    path: &Path,
    bytes: &[u8],
    link: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?
        .to_string_lossy();
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let temp_path = directory.join(format!(
        ".{name}.tmp-{}-{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));

    let result = write_temp(&temp_path, bytes).and_then(|()| match link(&temp_path, path) {
        Err(error) if cannot_link(&error) => create_in_place(path, bytes),
        other => other,
    });
    // The temporary name is never needed again. Once the target exists the call has succeeded, so
    // a failed cleanup or directory sync must not turn it into an error: both are best effort.
    let removed = std::fs::remove_file(&temp_path);
    result?;
    let _ = removed;
    let _ = File::open(directory).and_then(|directory| directory.sync_all());
    Ok(())
}

/// Creates `temp_path` (failing if it exists), writes `bytes` and syncs. The caller removes the
/// file again, also when this fails part way.
fn write_temp(temp_path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temp_path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// The fallback: create `path` exclusively and write in place.
fn create_in_place(path: &Path, bytes: &[u8]) -> io::Result<()> {
    create_new_with(path, |file| {
        file.write_all(bytes)?;
        file.sync_all()
    })
}

/// Creates `path` exclusively and fills it with `fill`. When `fill` fails the file is ours (the
/// exclusive create succeeded), so it is removed rather than left short, and the error of `fill` is
/// returned.
fn create_new_with(path: &Path, fill: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    if let Err(error) = fill(&mut file) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    Ok(())
}

/// Whether a failed link means the filesystem has no hard links, rather than "target exists" or a
/// real failure.
fn cannot_link(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Some(code) = error.raw_os_error() {
        return code == EPERM || code == EXDEV || code == ENOTSUP;
    }
    false
}

#[cfg(test)]
#[path = "write_new_tests.rs"]
mod tests;
