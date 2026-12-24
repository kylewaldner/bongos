//! Where a task's code is: the directory a feature that reads the code of a task (a diagram, say)
//! starts from.

use std::path::PathBuf;

use bongos_work_model::store::WorkTree;

use crate::repositories_engine::resolve_repository;
use crate::settings::Repository;
use crate::worktrees_engine::expand_home;

/// The code root of the task with `id`: its worktree (the task file's `worktree`, with `~`
/// expanded) when that is an existing directory, else the path of its repository in
/// `repositories` (see [`resolve_repository`]) when that is an existing directory, else `None`.
/// Never the task's own directory, which holds its files and notes, not its code. The order is
/// the one a chat uses to choose where its CLI runs.
pub fn code_root(tree: &WorkTree, id: &str, repositories: &[Repository]) -> Option<PathBuf> {
    let task = tree.task_by_id(id)?;
    let worktree = task
        .file
        .as_ref()
        .and_then(|file| file.worktree.as_deref())
        .map(expand_home)
        .filter(|path| path.is_dir() && *path != task.dir);
    if let Some(worktree) = worktree {
        return Some(worktree);
    }
    let repository = resolve_repository(tree, id, repositories)?;
    let path = expand_home(&repository.path);
    (path.is_dir() && path != task.dir).then_some(path)
}
