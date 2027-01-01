//! Where the files of workflow definitions are read from: a directory on disk, or any other set
//! of files (an in-memory set, a commit). Paths are relative to the source's root, with `/`
//! separators.

use std::io;
use std::path::{Component, Path, PathBuf};

use crate::{Definition, Diagnostic};

/// The folder of a project's definitions that holds each workflow in a folder of its own name.
pub const WORKFLOWS_FOLDER: &str = "workflows";

/// A check another crate adds to workflow validation: given a parsed definition and a source
/// rooted at the project's definitions, the problems it finds. The definition's own files are
/// under [`hook_folder`] in the source; the project's other folders (`lanes`, `policy`) are beside
/// `workflows`. A file the source lacks reads as [`io::ErrorKind::NotFound`], and the hook reports
/// nothing about what it cannot read.
#[derive(Clone)]
pub struct ValidationHook {
    id: usize,
    run: std::sync::Arc<HookBody>,
}

/// The body of a [`ValidationHook`].
type HookBody = dyn Fn(&Definition, &dyn DefinitionSource) -> Vec<Diagnostic> + Send + Sync;

/// A plain function a [`ValidationHook`] is made of, and the identity of a bound one.
pub type HookFn = fn(&Definition, &dyn DefinitionSource) -> Vec<Diagnostic>;

impl ValidationHook {
    /// The hook that calls `hook`; its identity is `hook`'s address.
    pub fn new(hook: HookFn) -> Self {
        Self {
            id: hook as usize,
            run: std::sync::Arc::new(hook),
        }
    }

    /// A hook that runs `body` (which holds the context it reads) and is identified as `identity`
    /// is: registering, removing and comparing treat it as the hook `identity`.
    pub fn bound(
        identity: HookFn,
        body: impl Fn(&Definition, &dyn DefinitionSource) -> Vec<Diagnostic> + Send + Sync + 'static,
    ) -> Self {
        Self {
            id: identity as usize,
            run: std::sync::Arc::new(body),
        }
    }

    /// The identity that hooks are compared and fingerprinted by.
    pub fn id(&self) -> usize {
        self.id
    }

    /// The diagnostics the hook reports on `definition`, read through `source`.
    pub fn run(&self, definition: &Definition, source: &dyn DefinitionSource) -> Vec<Diagnostic> {
        (self.run)(definition, source)
    }
}

impl PartialEq for ValidationHook {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl std::fmt::Debug for ValidationHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ValidationHook({:#x})", self.id)
    }
}

/// The validator of a node's `needs`, set by the crate that reads it.
pub type NeedsValidator = fn(&crate::definition::Node) -> Vec<Diagnostic>;

/// Where `definition`'s own files are in the source a [`ValidationHook`] reads:
/// `workflows/<name>`, with `/` separators and no trailing slash.
pub fn hook_folder(definition: &Definition) -> String {
    format!("{WORKFLOWS_FOLDER}/{}", definition.name)
}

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
