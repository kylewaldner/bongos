//! Where each `terminal: open` command starts its shell. Everything here is pure, so the
//! cascades are tested with injected inputs.

use std::path::{Path, PathBuf};

use bongos_chat::{CwdSource, resolve_scope};
use bongos_work::{Repository, expand_home};
use bongos_work_model::derive::{self, Shape};
use bongos_work_model::rules::Place;
use bongos_work_model::store::WorkTree;

/// What `terminal: open in worktree` says when it has no worktree to open.
pub const NO_WORKTREE: &str = "No task with a worktree is focused";

/// The session type asked of the chat cascade: only the cascade's repository step is used, so
/// any type that is not `implement` gives the same answer.
const SCOPE_TYPE: &str = "free";

/// The directory `terminal: open` starts in: the primary repository of the focused task's
/// project, found by the cascade a project chat uses, else `first_directory` (the first project
/// directory of the window).
pub fn resolve_open_directory(
    tree: Option<&WorkTree>,
    focused_task: Option<&str>,
    repositories: &[Repository],
    first_directory: Option<PathBuf>,
) -> Option<PathBuf> {
    let repository = tree
        .zip(focused_task)
        .and_then(|(tree, task)| primary_repository(tree, task, repositories));
    repository.or(first_directory)
}

fn primary_repository(tree: &WorkTree, task: &str, repositories: &[Repository]) -> Option<PathBuf> {
    let place = Place::locate(tree, task).ok()?;
    let top = place.project?.task.id()?;
    let scope = resolve_scope(tree, top, SCOPE_TYPE, repositories, None, None).ok()?;
    matches!(scope.cwd_source, CwdSource::Repository(_)).then_some(scope.cwd)
}

/// The worktree of the focused task, when it is a leaf whose recorded worktree exists.
pub fn resolve_worktree(tree: &WorkTree, focused_task: Option<&str>) -> Result<PathBuf, String> {
    focused_task
        .and_then(|id| Place::locate(tree, id).ok())
        .map(|place| place.task)
        .filter(|task| derive::shape(task, tree) == Shape::Leaf)
        .and_then(|task| task.file.as_ref()?.worktree.as_deref())
        .map(expand_home)
        .filter(|path| path.is_dir())
        .ok_or_else(|| NO_WORKTREE.to_string())
}

/// The directory typed for `terminal: open in directory`, with `~` expanded; refused with the
/// text to show when it is empty or not a directory.
pub fn resolve_directory_input(input: &str) -> Result<PathBuf, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("Type a directory".to_string());
    }
    let path = expand_home(input);
    if path.is_dir() {
        Ok(path)
    } else {
        Err(format!("{} is not a directory", path.display()))
    }
}

/// Where `terminal: open at home` starts: the `terminal.home_directory` setting, else the `HOME`
/// of the main shell's environment, else the process's `HOME`. Empty values count as unset.
pub fn resolve_home_directory(
    setting: Option<&str>,
    shell_environment_home: Option<&str>,
    process_home: Option<&Path>,
) -> Option<PathBuf> {
    let named = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(expand_home)
    };
    named(setting)
        .or_else(|| named(shell_environment_home))
        .or_else(|| {
            process_home
                .filter(|home| !home.as_os_str().is_empty())
                .map(Path::to_path_buf)
        })
}
