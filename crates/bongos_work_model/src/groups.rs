//! Branch-owning task groups: a group that declares a `[group_branch]` owns one branch for its
//! children.

use crate::store::{Task, WorkTree};

/// Whether the task declares a `[group_branch]`.
pub fn is_branch_group(task: &Task) -> bool {
    task.file
        .as_ref()
        .is_some_and(|file| file.group_branch.is_some())
}

/// The nearest branch-owning group above `task`, or `None` when no ancestor declares one. The
/// task itself is never returned.
pub fn branch_group_of<'a>(task: &Task, tree: &'a WorkTree) -> Option<&'a Task> {
    let mut path = Vec::new();
    for project in &tree.projects {
        if find_path(&project.task, task, &mut path) {
            return nearest(&path);
        }
    }
    for activity in &tree.activities {
        for oneoff in &activity.oneoffs {
            if find_path(oneoff, task, &mut path) {
                return nearest(&path);
            }
        }
    }
    None
}

fn nearest<'a>(ancestors: &[&'a Task]) -> Option<&'a Task> {
    ancestors
        .iter()
        .rev()
        .copied()
        .find(|ancestor| is_branch_group(ancestor))
}

/// Fills `path` with the ancestors of `target` under `root`, outermost first, and returns whether
/// `target` was found.
fn find_path<'a>(root: &'a Task, target: &Task, path: &mut Vec<&'a Task>) -> bool {
    if root.dir == target.dir {
        return true;
    }
    path.push(root);
    for child in &root.children {
        if find_path(child, target, path) {
            return true;
        }
    }
    path.pop();
    false
}
