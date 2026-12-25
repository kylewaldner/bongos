//! Where the files of workflow definitions are read from: a directory on disk, or any other set
//! of files (an in-memory set, a commit). Paths are relative to the source's root, with `/`
//! separators.

use std::io;
use std::path::{Component, Path, PathBuf};

/// A set of files read by relative path.
pub trait DefinitionSource {
    /// The bytes of the file at `path`; a missing file is [`io::ErrorKind::NotFound`].
    fn read(&self, path: &str) -> io::Result<Vec<u8>>;

    /// The files under the directory `dir` (`""` is the root), recursively, relative to `dir` with
    /// `/` separators, sorted. A missing or unreadable directory lists nothing.
    fn list(&self, dir: &str) -> io::Result<Vec<String>>;
}

/// [`DefinitionSource`] over a directory on disk.
#[derive(Debug, Clone)]
pub struct FsSource {
    root: PathBuf,
}

impl FsSource {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn path(&self, relative: &str) -> io::Result<PathBuf> {
        let safe = Path::new(relative)
            .components()
            .all(|component| matches!(component, Component::Normal(_) | Component::CurDir));
        if !safe {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a relative path",
            ));
        }
        Ok(self.root.join(relative))
    }
}

impl DefinitionSource for FsSource {
    fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        std::fs::read(self.path(path)?)
    }

    /// Symbolic links to directories are not followed.
    fn list(&self, dir: &str) -> io::Result<Vec<String>> {
        fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) {
            let Ok(listing) = std::fs::read_dir(dir) else {
                return;
            };
            for item in listing.flatten() {
                let name = item.file_name().to_string_lossy().into_owned();
                let relative = if prefix.is_empty() {
                    name
                } else {
                    format!("{prefix}/{name}")
                };
                match item.file_type() {
                    Ok(kind) if kind.is_dir() => walk(&item.path(), &relative, out),
                    Ok(_) => out.push(relative),
                    Err(_) => {}
                }
            }
        }
        let mut files = Vec::new();
        walk(&self.path(dir)?, "", &mut files);
        files.sort();
        Ok(files)
    }
}

/// The text of `bytes` as `std::fs::read_to_string` reports it.
pub fn utf8(bytes: Vec<u8>) -> io::Result<String> {
    String::from_utf8(bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "stream did not contain valid UTF-8",
        )
    })
}
