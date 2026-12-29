//! Loading a checkout's `definitions/` folder: a sorted walk that opens each regular file once,
//! read-only, and turns what it cannot load into problems instead of stopping.
//!
//! Nothing is written, nothing is executed, and no git or network is used. The only limits are the
//! size-and-kind limits (check 1 itself has no size limit).
//!
//! Symbolic links are never followed or read, wherever they point: a link that is dangling, that
//! resolves outside the checkout, or that resolves inside it is each a problem on the link. Treating
//! an inside link as its target would make a file count under two names, so it is not done.
//! Anything that is not a regular file, a folder or a link (a FIFO, a socket, a device) is a
//! problem and is never opened.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::Path;

use bongos_definitions_check_model::{DefinitionFiles, Diagnostic, Group, definitions_relative};
use bongos_project_repo_model::checks::{IMAGE_EXTENSIONS, SizeLimits};

/// The rule name of every problem found while loading.
pub const LOAD_RULE: &str = "load";

const DEFINITIONS_DIR: &str = "definitions";

/// Why a checkout could not be loaded at all. Both map to exit class 2 (`ExitClass::CannotRun`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// The path is not an existing folder.
    NoCheckout,
    /// The checkout has no `definitions/` folder.
    NoDefinitions,
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::NoCheckout => f.write_str("the path is not an existing folder"),
            LoadError::NoDefinitions => f.write_str("the checkout has no definitions/ folder"),
        }
    }
}

impl std::error::Error for LoadError {}

/// Opens and reads one file; a test replaces it to count or fail reads. It returns at most
/// `limit + 1` bytes, so a result longer than `limit` means the file is too large.
pub(crate) trait FileReader {
    fn read(&self, path: &Path, limit: u64) -> io::Result<Vec<u8>>;
}

/// Reads through `std::fs`, opening the file read-only. On unix the open never follows a link and
/// never blocks on a FIFO, and the opened handle must be a regular file.
pub(crate) struct FsReader;

impl FileReader for FsReader {
    fn read(&self, path: &Path, limit: u64) -> io::Result<Vec<u8>> {
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options.open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::other("not a regular file"));
        }
        if metadata.len() > limit {
            return Err(io::Error::other(format!(
                "{} bytes, over the limit of {limit} bytes",
                metadata.len()
            )));
        }
        let mut bytes = Vec::new();
        file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

/// The files of `path/definitions/`, keyed by checkout-relative `/` paths such as
/// `definitions/project.toml`, and the problems found while loading them, sorted, each with its
/// file relative to `definitions/`.
pub fn load_checkout(
    path: &Path,
    limits: &SizeLimits,
) -> Result<(DefinitionFiles, Vec<(Group, Diagnostic)>), LoadError> {
    load_checkout_with(path, limits, &FsReader)
}

pub(crate) fn load_checkout_with(
    path: &Path,
    limits: &SizeLimits,
    reader: &dyn FileReader,
) -> Result<(DefinitionFiles, Vec<(Group, Diagnostic)>), LoadError> {
    if !fs::metadata(path).is_ok_and(|metadata| metadata.is_dir()) {
        return Err(LoadError::NoCheckout);
    }
    let root = fs::canonicalize(path).map_err(|_| LoadError::NoCheckout)?;
    let definitions = root.join(DEFINITIONS_DIR);
    let metadata = fs::symlink_metadata(&definitions).map_err(|_| LoadError::NoDefinitions)?;
    let mut loader = Loader {
        root: &root,
        limits,
        reader,
        files: DefinitionFiles::new(),
        problems: Vec::new(),
    };
    if metadata.file_type().is_symlink() {
        loader.symlink_problem(&definitions, DEFINITIONS_DIR.to_string());
    } else if metadata.is_dir() {
        loader.walk(&definitions, DEFINITIONS_DIR);
    } else {
        return Err(LoadError::NoDefinitions);
    }
    let Loader {
        files,
        mut problems,
        ..
    } = loader;
    problems.sort_by(|(_, a), (_, b)| a.print_key().cmp(&b.print_key()));
    problems.dedup_by(|(_, later), (_, earlier)| later.print_key() == earlier.print_key());
    Ok((files, problems))
}

struct Loader<'a> {
    root: &'a Path,
    limits: &'a SizeLimits,
    reader: &'a dyn FileReader,
    files: DefinitionFiles,
    problems: Vec<(Group, Diagnostic)>,
}

impl Loader<'_> {
    fn problem(&mut self, file: String, message: impl Into<String>) {
        self.problems
            .push((Group::Definitions, load_problem(&file, message)));
    }

    fn walk(&mut self, dir: &Path, key: &str) {
        // The folder may have been swapped for a link since it was inspected.
        if !fs::symlink_metadata(dir).is_ok_and(|metadata| metadata.is_dir()) {
            self.problem(
                key.to_string(),
                "cannot list the folder: it changed or is a link",
            );
            return;
        }
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) => {
                self.problem(key.to_string(), format!("cannot list the folder: {error}"));
                return;
            }
        };
        let mut names: Vec<OsString> = Vec::new();
        for entry in entries {
            match entry {
                Ok(entry) => names.push(entry.file_name()),
                Err(error) => {
                    self.problem(key.to_string(), format!("cannot list the folder: {error}"));
                }
            }
        }
        names.sort();
        for name in names {
            let path = dir.join(&name);
            let Some(name) = name.to_str() else {
                let lossy = format!("{key}/{}", name.to_string_lossy());
                self.problem(lossy, "the name is not UTF-8");
                continue;
            };
            let child_key = format!("{key}/{name}");
            self.entry(&path, child_key);
        }
    }

    fn entry(&mut self, path: &Path, key: String) {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) => {
                self.problem(key, format!("cannot read: {error}"));
                return;
            }
        };
        let kind = metadata.file_type();
        if kind.is_symlink() {
            self.symlink_problem(path, key);
        } else if kind.is_dir() {
            self.walk(path, &key);
        } else if kind.is_file() {
            self.file(path, key, metadata.len());
        } else {
            self.problem(key, "not a regular file, folder or link; not read");
        }
    }

    fn symlink_problem(&mut self, path: &Path, key: String) {
        let message = match fs::canonicalize(path) {
            Err(_) => "a symbolic link whose target does not exist; not followed",
            Ok(target) if !target.starts_with(self.root) => {
                "a symbolic link to outside the checkout; not followed"
            }
            Ok(_) => "a symbolic link; links are not followed",
        };
        self.problem(key, message);
    }

    fn file(&mut self, path: &Path, key: String, len: u64) {
        let image = is_image(&key);
        let limit = if image {
            self.limits.image_limit_bytes
        } else {
            self.limits.text_file_limit_bytes
        };
        if len > limit {
            self.problem(key, too_large(len, limit, image));
            return;
        }
        let bytes = match self.reader.read(path, limit) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.problem(key, format!("cannot read: {error}"));
                return;
            }
        };
        // The file may have grown between the size check and the read.
        if bytes.len() as u64 > limit {
            let what = if image { "image" } else { "text file" };
            self.problem(
                key,
                format!("over the {what} limit of {limit} bytes; not read"),
            );
            return;
        }
        if !image && std::str::from_utf8(&bytes).is_err() {
            self.problem(key, "not valid UTF-8 text");
            return;
        }
        self.files.insert(key, bytes);
    }
}

/// The `load` problem of the checkout-relative `path` (`definitions/...`) with `message`.
pub fn load_problem(path: &str, message: impl Into<String>) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(definitions_relative(path), message);
    diagnostic.rule = LOAD_RULE.to_string();
    diagnostic
}

fn too_large(len: u64, limit: u64, image: bool) -> String {
    let what = if image { "image" } else { "text file" };
    format!("{len} bytes, over the {what} limit of {limit} bytes; not read")
}

/// An image by extension, the way check 7 (`size-and-kind`) decides it.
fn is_image(key: &str) -> bool {
    let name = key.rsplit('/').next().unwrap_or(key);
    name.rsplit_once('.').is_some_and(|(_, extension)| {
        IMAGE_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str())
    })
}
