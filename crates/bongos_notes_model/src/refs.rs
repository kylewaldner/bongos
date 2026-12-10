//! Resolving a note reference such as `notes/spec.md`.

use std::path::{Component, Path, PathBuf};

/// Where a reference was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// Under the task directory.
    Task(PathBuf),
    /// Under the project directory.
    Project(PathBuf),
    /// An absolute path that exists.
    Absolute(PathBuf),
    Broken,
}

/// Resolves `text` against the task directory, then the project directory. An absolute path
/// resolves when it exists. A relative path with a `..` component is broken, so a reference can
/// never leave the directory it is relative to.
pub fn resolve(text: &str, task_dir: &Path, project_dir: &Path) -> Resolution {
    let text = text.trim();
    if text.is_empty() {
        return Resolution::Broken;
    }
    let path = Path::new(text);
    if path.is_absolute() {
        return if path.exists() {
            Resolution::Absolute(path.to_path_buf())
        } else {
            Resolution::Broken
        };
    }
    let safe = path
        .components()
        .all(|component| matches!(component, Component::Normal(_) | Component::CurDir));
    if !safe {
        return Resolution::Broken;
    }
    let in_task = task_dir.join(path);
    if in_task.exists() {
        return Resolution::Task(in_task);
    }
    let in_project = project_dir.join(path);
    if in_project.exists() {
        return Resolution::Project(in_project);
    }
    Resolution::Broken
}
