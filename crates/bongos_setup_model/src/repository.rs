//! Pure-ish helpers for the repository step: normalizing a typed path, checking that it is a git
//! repository, naming a new list entry, and judging the health of a saved entry.

use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Why a typed or picked path cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathProblem {
    NotFound,
    NotADirectory,
    NotGit,
    /// A part of the path is not a folder, or the symlinks on it loop; trying again does not
    /// help.
    Unresolvable(String),
    Unreadable(String),
}

impl fmt::Display for PathProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PathProblem::NotFound => write!(f, "Folder not found"),
            PathProblem::NotADirectory => write!(f, "Not a folder"),
            PathProblem::NotGit => write!(f, "Not a git repository"),
            PathProblem::Unresolvable(why) => write!(f, "Cannot resolve: {why}"),
            PathProblem::Unreadable(why) => write!(f, "Cannot read: {why}"),
        }
    }
}

/// Whether `error` says the path itself cannot be followed (a part of it is not a folder, or its
/// symlinks loop), rather than that it could not be read this time.
fn is_unresolvable(error: &std::io::Error) -> bool {
    if error.kind() == ErrorKind::NotADirectory {
        return true;
    }
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ELOOP) {
        return true;
    }
    false
}

fn expand(input: &str, home: &Path, cwd: Option<&Path>) -> PathBuf {
    let input = input.trim();
    if input == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = input.strip_prefix("~/") {
        return home.join(rest);
    }
    let path = PathBuf::from(input);
    match cwd {
        Some(cwd) if path.is_relative() => cwd.join(path),
        _ => path,
    }
}

/// Turns typed text into an absolute, canonical path: trims, expands a leading `~`, resolves a
/// relative path against `cwd`, and follows symlinks.
pub fn normalize(input: &str, home: &Path, cwd: &Path) -> Result<PathBuf, PathProblem> {
    let full = expand(input, home, Some(cwd));
    std::fs::canonicalize(&full).map_err(|error| match error.kind() {
        ErrorKind::NotFound => PathProblem::NotFound,
        _ if is_unresolvable(&error) => PathProblem::Unresolvable(error.to_string()),
        _ => PathProblem::Unreadable(error.to_string()),
    })
}

/// Checks that `path` is a directory holding a `.git` directory or file. Runs no git process.
pub fn git_check(path: &Path) -> Result<(), PathProblem> {
    let metadata = std::fs::metadata(path).map_err(|error| match error.kind() {
        ErrorKind::NotFound => PathProblem::NotFound,
        _ => PathProblem::Unreadable(error.to_string()),
    })?;
    if !metadata.is_dir() {
        return Err(PathProblem::NotADirectory);
    }
    match std::fs::symlink_metadata(path.join(".git")) {
        Ok(git) if git.is_dir() || git.is_file() => Ok(()),
        Ok(_) => Err(PathProblem::NotGit),
        Err(error) if error.kind() == ErrorKind::NotFound => Err(PathProblem::NotGit),
        Err(error) => Err(PathProblem::Unreadable(error.to_string())),
    }
}

/// A repository already in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingEntry {
    pub name: String,
    pub path: PathBuf,
}

/// The entry to append for a newly picked folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEntry {
    pub name: String,
    pub path: PathBuf,
}

/// Why a picked folder is not added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddRefusal {
    Duplicate { name: String },
}

impl fmt::Display for AddRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AddRefusal::Duplicate { name } => write!(f, "Already listed as {name}"),
        }
    }
}

/// Decides the entry to append for `picked`. Never changes or drops an existing entry: a picked
/// path equal to an existing one is refused, otherwise the name is the folder name, suffixed
/// `-2`, `-3`, ... while taken.
pub fn plan_add(existing: &[ExistingEntry], picked: &Path) -> Result<NewEntry, AddRefusal> {
    if let Some(same) = existing.iter().find(|entry| entry.path == picked) {
        return Err(AddRefusal::Duplicate {
            name: same.name.clone(),
        });
    }
    let base = picked
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| picked.to_string_lossy().into_owned());
    let taken = |name: &str| existing.iter().any(|entry| entry.name == name);
    let mut name = base.clone();
    let mut counter = 2;
    while taken(&name) {
        name = format!("{base}-{counter}");
        counter += 1;
    }
    Ok(NewEntry {
        name,
        path: picked.to_path_buf(),
    })
}

/// The state of a saved repository path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepositoryHealth {
    Ok,
    FolderNotFound,
    NotADirectory,
    NotGit,
    Unreadable(String),
}

impl fmt::Display for RepositoryHealth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RepositoryHealth::Ok => write!(f, "OK"),
            RepositoryHealth::FolderNotFound => write!(f, "Folder not found"),
            RepositoryHealth::NotADirectory => write!(f, "Not a folder"),
            RepositoryHealth::NotGit => write!(f, "Not a git repository"),
            RepositoryHealth::Unreadable(why) => write!(f, "Cannot read: {why}"),
        }
    }
}

/// Judges a saved path as written (`~` expanded, never canonicalized).
pub fn health(path_text: &str, home: &Path) -> RepositoryHealth {
    let path = expand(path_text, home, None);
    match git_check(&path) {
        Ok(()) => RepositoryHealth::Ok,
        Err(PathProblem::NotFound) => RepositoryHealth::FolderNotFound,
        Err(PathProblem::NotADirectory) => RepositoryHealth::NotADirectory,
        Err(PathProblem::NotGit) => RepositoryHealth::NotGit,
        Err(PathProblem::Unresolvable(why) | PathProblem::Unreadable(why)) => {
            RepositoryHealth::Unreadable(why)
        }
    }
}
