//! Which tree a task's checks run in. The first of these that exists wins: the worktree of the
//! task's active workflow run, the tree a lane serves ([`TaskTrees::tip`]), the worktree of the
//! task's last ended run, and the `worktree` of the task's file. A task with none has no tree to
//! check. A workflow checks node in a fan-out branch runs in that branch's worktree instead, and
//! is refused when it is not there.

use std::path::{Path, PathBuf};

use bongos_project_repo::ProjectRepo;
use bongos_workflow::{RunId, WorkflowEngine};
use gpui::App;

use crate::trees::TaskTrees;

/// A tree a task's checks run in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskTree {
    pub path: PathBuf,
    /// The workflow run whose worktree this is, when it is a run's.
    pub run: Option<RunId>,
}

/// What a project run works on and where, as the workflow engine knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRunTree {
    /// The project task id of the run's subject.
    pub project: String,
    /// The tree the run works in; `None` for a run in its own work directory, or while its tree
    /// is not made yet.
    pub path: Option<PathBuf>,
    /// The repository the run's tree is a worktree of; `None` unless the tree is of a repository.
    pub repo: Option<PathBuf>,
    /// The branch the run's branch was made from; `None` unless the tree is of a repository.
    pub base: Option<String>,
}

/// What the workflow engine knows about a task's runs, as a seam so a test needs no engine.
pub trait RunWorktrees: 'static {
    /// The active run of the task and its worktree.
    fn active(&self, task_id: &str, cx: &App) -> Option<(RunId, PathBuf)>;
    /// The run of the task that ended last and its worktree; the caller checks it still exists.
    fn last_ended(&self, task_id: &str, cx: &App) -> Option<(RunId, PathBuf)>;
    /// The task workflow run `run` works on.
    fn task_of(&self, _run: &str, _cx: &App) -> Option<String> {
        None
    }
    /// The worktree of fan-out branch `index` of node `fan` in run `run`, whether or not it
    /// exists now.
    fn branch_worktree(&self, _run: &str, _fan: &str, _index: u32, _cx: &App) -> Option<PathBuf> {
        None
    }
    /// What project run `run` works on and where; `None` for a task run or an unknown run.
    fn project_run(&self, _run: &str, _cx: &App) -> Option<ProjectRunTree> {
        None
    }
    /// The project repository of run `run` as the engine placed it at the run's start, read
    /// without the engine's lock on its runs, so a freeze the engine asks for inside its own
    /// tick may call it; `None` for an unknown run or one not placed yet. The run's subject (its
    /// project's top task) has another id than the repository, so this is no lookup by task.
    fn project_of_run(&self, _run: &str, _cx: &App) -> Option<ProjectRepo> {
        None
    }
    /// The name of the workflow run `run` runs; `None` for an unknown run.
    fn workflow_of(&self, _run: &str, _cx: &App) -> Option<String> {
        None
    }
}

/// [`RunWorktrees`] over the app's workflow engine; nothing while there is none.
pub struct WorkflowRunWorktrees;

impl RunWorktrees for WorkflowRunWorktrees {
    fn active(&self, task_id: &str, cx: &App) -> Option<(RunId, PathBuf)> {
        cx.try_global::<WorkflowEngine>()?
            .active_run_worktree(task_id)
    }

    fn last_ended(&self, task_id: &str, cx: &App) -> Option<(RunId, PathBuf)> {
        let engine = cx.try_global::<WorkflowEngine>()?;
        engine.read(|view| {
            let active = view.active_run_id(task_id);
            view.all_runs()
                .into_iter()
                .rev()
                .filter(|run| Some(run) != active.as_ref())
                .filter(|run| view.task_of(run) == Some(task_id))
                .find_map(|run| {
                    let path = view.worktree(&run)?.path.clone();
                    Some((run, path))
                })
        })
    }

    fn task_of(&self, run: &str, cx: &App) -> Option<String> {
        let engine = cx.try_global::<WorkflowEngine>()?;
        engine.read(|view| view.task_of(run).map(str::to_string))
    }

    fn branch_worktree(&self, run: &str, fan: &str, index: u32, cx: &App) -> Option<PathBuf> {
        let engine = cx.try_global::<WorkflowEngine>()?;
        engine.read(|view| {
            let run_dir = &view.worktree(run)?.run_dir;
            Some(bongos_workflow::worktrees::branch_worktree_path(
                run_dir, fan, index,
            ))
        })
    }

    fn project_run(&self, run: &str, cx: &App) -> Option<ProjectRunTree> {
        let engine = cx.try_global::<WorkflowEngine>()?;
        let facts = engine.read(|view| view.project_run(run))?;
        Some(ProjectRunTree {
            project: facts.project,
            path: facts.path,
            repo: facts.repo,
            base: facts.base,
        })
    }

    fn project_of_run(&self, run: &str, cx: &App) -> Option<ProjectRepo> {
        cx.try_global::<WorkflowEngine>()?.run_project_repo(run)
    }

    fn workflow_of(&self, run: &str, cx: &App) -> Option<String> {
        let engine = cx.try_global::<WorkflowEngine>()?;
        let workflow =
            engine.read(|view| view.record(run).map(|record| record.workflow.clone()))?;
        Some(workflow).filter(|name| !name.is_empty())
    }
}

/// The tree of `task_id` in repository `repo` (its own repository; `None` when the task names
/// none), or `None` when no source has one.
pub(crate) fn resolve_task_tree(
    task_id: &str,
    repo: Option<&str>,
    file_worktree: Option<&Path>,
    runs: &dyn RunWorktrees,
    trees: Option<&dyn TaskTrees>,
    cx: &App,
) -> Option<TaskTree> {
    if let Some((run, path)) = runs.active(task_id, cx) {
        return Some(TaskTree {
            path,
            run: Some(run),
        });
    }
    if let Some(path) = repo
        .zip(trees)
        .and_then(|(repo, trees)| trees.tip(task_id, repo))
    {
        return Some(TaskTree { path, run: None });
    }
    if let Some((run, path)) = runs.last_ended(task_id, cx)
        && path.is_dir()
    {
        return Some(TaskTree {
            path,
            run: Some(run),
        });
    }
    file_worktree
        .filter(|path| path.is_dir())
        .map(|path| TaskTree {
            path: path.to_path_buf(),
            run: None,
        })
}
