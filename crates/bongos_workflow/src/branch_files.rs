//! Reading the files a node declares from a branch's worktree.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

use bongos_workflow_model::branch_files::{CollectedFile, FileDecl, size_text};
use sha2::{Digest, Sha256};

/// Reads every declared file of `worktree`, one result per declaration in declared order. The
/// first file that is not acceptable fails the whole call with a detail that starts with its
/// name; nothing partial is returned.
pub fn collect(worktree: &Path, decls: &[FileDecl]) -> Result<Vec<CollectedFile>, String> {
    if decls.is_empty() {
        return Ok(Vec::new());
    }
    let root = worktree.canonicalize().map_err(|error| {
        format!(
            "{}: {} could not be read: {error}",
            decls[0].name, decls[0].path
        )
    })?;
    decls.iter().map(|decl| collect_one(&root, decl)).collect()
}

enum Resolved {
    Present(PathBuf),
    Missing,
}

fn collect_one(root: &Path, decl: &FileDecl) -> Result<CollectedFile, String> {
    let name = &decl.name;
    let path = &decl.path;
    let unreadable = |error: std::io::Error| format!("{name}: {path} could not be read: {error}");

    let resolved = match resolve(root, path) {
        Ok(Resolved::Present(resolved)) => resolved,
        Ok(Resolved::Missing) => return missing(decl),
        Err(Failure::Outside) => return Err(format!("{name}: {path} leaves the worktree")),
        Err(Failure::Io(error)) => return Err(unreadable(error)),
    };

    // Check the kind before opening: opening a named pipe would block until a writer comes.
    let before = match fs::metadata(&resolved) {
        Ok(metadata) => metadata,
        Err(error) if is_missing(&error) => return missing(decl),
        Err(error) => return Err(unreadable(error)),
    };
    if !before.is_file() {
        return Err(format!("{name}: {path} is not a regular file"));
    }
    let file = match open(&resolved) {
        Ok(file) => file,
        Err(error) if is_missing(&error) => return missing(decl),
        Err(error) => return Err(unreadable(error)),
    };
    let metadata = file.metadata().map_err(unreadable)?;
    if !metadata.is_file() {
        return Err(format!("{name}: {path} is not a regular file"));
    }
    // The path could have been swapped between the checks and the open: confirm the open file
    // is the one that was checked, and that it is still inside the worktree.
    if !same_file(&before, &metadata) {
        return Err(format!("{name}: {path} changed while it was being read"));
    }
    if !opened_inside(&file, root) {
        return Err(format!("{name}: {path} leaves the worktree"));
    }

    let limit = decl.limit();
    let mut content = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut content)
        .map_err(unreadable)?;
    if content.len() as u64 > limit {
        let real = metadata.len().max(content.len() as u64);
        return Err(format!(
            "{name}: {path} is {}, above max_bytes {}",
            size_text(real),
            size_text(limit)
        ));
    }

    let sha256 = Sha256::digest(&content)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let bytes = content.len() as u64;
    let text =
        String::from_utf8(content).map_err(|_| format!("{name}: {path} is not UTF-8 text"))?;
    Ok(CollectedFile {
        name: name.clone(),
        path: path.clone(),
        bytes,
        missing: false,
        sha256,
        text: Some(text),
    })
}

/// Opens for reading without blocking, so a file swapped for a named pipe after the kind check
/// cannot hang the call.
#[cfg(unix)]
fn open(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

#[cfg(not(unix))]
fn open(path: &Path) -> std::io::Result<File> {
    File::open(path)
}

#[cfg(unix)]
fn same_file(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    before.dev() == after.dev() && before.ino() == after.ino()
}

#[cfg(not(unix))]
fn same_file(_before: &fs::Metadata, _after: &fs::Metadata) -> bool {
    true
}

/// Whether the kernel's own name for the open file is inside `root`. When that name cannot be
/// read, the device and inode check stands alone.
#[cfg(target_os = "linux")]
fn opened_inside(file: &File, root: &Path) -> bool {
    use std::os::fd::AsRawFd;
    match fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())) {
        Ok(target) => target.starts_with(root),
        Err(_) => true,
    }
}

#[cfg(not(target_os = "linux"))]
fn opened_inside(_file: &File, _root: &Path) -> bool {
    true
}

/// Not found, or a component of the path is a file rather than a folder.
fn is_missing(error: &std::io::Error) -> bool {
    if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) {
        return true;
    }
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ENOTDIR) {
        return true;
    }
    false
}

fn missing(decl: &FileDecl) -> Result<CollectedFile, String> {
    if !decl.optional {
        return Err(format!(
            "{}: {} is missing and not marked optional",
            decl.name, decl.path
        ));
    }
    Ok(CollectedFile {
        name: decl.name.clone(),
        path: decl.path.clone(),
        bytes: 0,
        missing: true,
        sha256: String::new(),
        text: None,
    })
}

enum Failure {
    Outside,
    Io(std::io::Error),
}

/// Where `path` lands inside the canonical `root`: the canonical file, or missing when it does
/// not exist. A path that lands outside fails even when nothing exists there.
fn resolve(root: &Path, path: &str) -> Result<Resolved, Failure> {
    let joined = root.join(path);
    match joined.canonicalize() {
        Ok(canonical) => {
            return if canonical.starts_with(root) {
                Ok(Resolved::Present(canonical))
            } else {
                Err(Failure::Outside)
            };
        }
        Err(error) if is_missing(&error) => {}
        Err(error) => return Err(Failure::Io(error)),
    }

    // Nothing is there. Still refuse a path that would be outside the worktree if it existed:
    // walk it the way the system would, following every link that exists (so `link/..` is the
    // parent of the link's target), and treat only what follows the first absent name lexically.
    let landing = walk(root, Path::new(path)).map_err(Failure::Io)?;
    if landing.starts_with(root) {
        Ok(Resolved::Missing)
    } else {
        Err(Failure::Outside)
    }
}

/// The most links one walk follows before it gives up, as Linux does.
const MAX_LINKS: usize = 40;

/// Where `path`, taken from `root`, would land: existing names resolved through their links, and
/// the rest, from the first name that does not exist (or sits under a file), applied lexically.
fn walk(root: &Path, path: &Path) -> std::io::Result<PathBuf> {
    let mut current = root.to_path_buf();
    let mut pending: VecDeque<PathBuf> = components(path);
    let mut links = 0;
    let mut absent = false;
    while let Some(part) = pending.pop_front() {
        match part.components().next() {
            Some(Component::Prefix(_) | Component::RootDir) => current.push(&part),
            Some(Component::CurDir) | None => {}
            Some(Component::ParentDir) => {
                current.pop();
            }
            Some(Component::Normal(_)) => {
                let candidate = current.join(&part);
                if absent {
                    current = candidate;
                    continue;
                }
                match fs::symlink_metadata(&candidate) {
                    Ok(metadata) if metadata.file_type().is_symlink() => {
                        links += 1;
                        if links > MAX_LINKS {
                            return Err(std::io::Error::other("too many levels of links"));
                        }
                        let target = fs::read_link(&candidate)?;
                        for (index, piece) in components(&target).into_iter().enumerate() {
                            pending.insert(index, piece);
                        }
                    }
                    Ok(metadata) => {
                        // A name under a file cannot exist: the rest is absent.
                        absent = !metadata.is_dir();
                        current = candidate;
                    }
                    Err(error) if is_missing(&error) => {
                        absent = true;
                        current = candidate;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
    }
    Ok(current)
}

fn components(path: &Path) -> VecDeque<PathBuf> {
    path.components()
        .map(|component| PathBuf::from(component.as_os_str()))
        .collect()
}
