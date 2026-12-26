//! The tasks the Work store knows, as the worktree directories the task column matches rows to.

use bongos_buffer_list_model::{TaskLabel, TaskWorktree};
use bongos_work_engine::{WorkStore, worktrees_engine::expand_home};
use gpui::App;

/// The worktree of every task that has one. Empty when there is no Work store or no tree yet.
pub(crate) fn task_worktrees(cx: &App) -> Vec<TaskWorktree> {
    let Some(tree) = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot()) else {
        return Vec::new();
    };
    let mut worktrees = Vec::new();
    let mut collect = |project: &str, task: &bongos_work_model::store::Task| {
        for task in task.walk() {
            let Some(file) = task.file.as_ref() else {
                continue;
            };
            let Some(worktree) = file.worktree.as_deref() else {
                continue;
            };
            worktrees.push(TaskWorktree {
                path: expand_home(worktree),
                label: TaskLabel {
                    id: file.id.as_str().into(),
                    project: project.to_string(),
                    name: file.goal.clone(),
                },
            });
        }
    };
    for project in &tree.projects {
        let name = project
            .file
            .as_ref()
            .map_or(project.slug.as_str(), |file| file.title.as_str());
        collect(name, &project.task);
    }
    for activity in &tree.activities {
        for oneoff in &activity.oneoffs {
            collect(&activity.slug, oneoff);
        }
    }
    worktrees
}
