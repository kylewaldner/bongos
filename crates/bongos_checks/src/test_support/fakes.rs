//! Fakes of the two seams the checks engine reads: the task source and the workflow runs.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use bongos_project_repo::ProjectRepo;
use bongos_workflow::RunId;
use gpui::App;

use crate::task_source::{TaskChecks, TaskSource};
use crate::task_tree::{ProjectRunTree, RunWorktrees};

/// A [`TaskSource`] whose answers the test sets; everything it holds is behind a cell, so a test
/// changes it while the engine holds the source.
#[derive(Default)]
pub struct FakeTaskSource {
    /// The tasks by id.
    pub tasks: RefCell<BTreeMap<String, TaskChecks>>,
    /// The ids of the tasks that are done or cancelled.
    pub done: RefCell<HashSet<String>>,
    /// The primary checkout of each code repository by name.
    pub repositories: RefCell<BTreeMap<String, PathBuf>>,
    /// The open project repositories. When none is set, the project of the first task is the
    /// only one.
    pub projects: RefCell<Vec<ProjectRepo>>,
    /// The open project repository of each project task.
    pub project_tasks: RefCell<BTreeMap<String, ProjectRepo>>,
    /// Whether a project is found by its id; off, none is.
    pub open: Cell<bool>,
}

impl FakeTaskSource {
    /// A source that knows `task` under its id.
    pub fn with_task(self, task: TaskChecks) -> Self {
        self.tasks.borrow_mut().insert(task.task_id.clone(), task);
        self
    }

    /// A source in which the tasks `ids` are done.
    pub fn with_done(self, ids: &[&str]) -> Self {
        self.done
            .borrow_mut()
            .extend(ids.iter().map(|id| id.to_string()));
        self
    }

    /// A source that has the code repository `name` checked out at `path`.
    pub fn with_repository(self, name: &str, path: PathBuf) -> Self {
        self.repositories
            .borrow_mut()
            .insert(name.to_string(), path);
        self
    }

    /// A source with `repo` open, found by its id.
    pub fn with_project(self, repo: ProjectRepo) -> Self {
        self.projects.borrow_mut().push(repo);
        self.open.set(true);
        self
    }

    /// A source in which `repo` is the open repository of the project task `task_id`.
    pub fn with_project_of_task(self, task_id: &str, repo: ProjectRepo) -> Self {
        self.project_tasks
            .borrow_mut()
            .insert(task_id.to_string(), repo);
        self
    }
}

impl TaskSource for FakeTaskSource {
    fn task(&self, task_id: &str, _: &App) -> Option<TaskChecks> {
        self.tasks.borrow().get(task_id).cloned()
    }

    fn done_tasks(&self, _: &App) -> HashSet<String> {
        self.done.borrow().clone()
    }

    fn code_repository(&self, name: &str, _: &App) -> Option<PathBuf> {
        self.repositories.borrow().get(name).cloned()
    }

    fn project(&self, project_id: &str, cx: &App) -> Option<ProjectRepo> {
        if !self.open.get() {
            return None;
        }
        self.projects(cx)
            .into_iter()
            .find(|repo| repo.location().id == project_id)
    }

    fn projects(&self, _: &App) -> Vec<ProjectRepo> {
        let projects = self.projects.borrow();
        if !projects.is_empty() {
            return projects.clone();
        }
        self.tasks
            .borrow()
            .values()
            .map(|task| task.project.clone())
            .take(1)
            .collect()
    }

    fn project_of_task(&self, task_id: &str, _: &App) -> Option<ProjectRepo> {
        self.project_tasks.borrow().get(task_id).cloned()
    }
}

/// A workflow engine with no run at all.
pub struct NoRuns;

impl RunWorktrees for NoRuns {
    fn active(&self, _: &str, _: &App) -> Option<(RunId, PathBuf)> {
        None
    }

    fn last_ended(&self, _: &str, _: &App) -> Option<(RunId, PathBuf)> {
        None
    }
}

/// The workflow engine's answers, set by the test; it is only ever asked.
#[derive(Default)]
pub struct FakeRuns {
    /// The active run of every task and its worktree.
    pub active: RefCell<Option<(RunId, PathBuf)>>,
    /// The run of every task that ended last and its worktree.
    pub ended: RefCell<Option<(RunId, PathBuf)>>,
    /// How often [`RunWorktrees::active`] was asked.
    pub asked: Cell<u32>,
    /// The worktree of every fan-out branch.
    pub branch: RefCell<Option<PathBuf>>,
    /// What every project run works on.
    pub project_run: RefCell<Option<ProjectRunTree>>,
    /// The project repository the engine placed every run in.
    pub placed: RefCell<Option<ProjectRepo>>,
    /// The task every run works on: `Some(None)` is no task, and unset is no task too.
    pub task: RefCell<Option<Option<String>>>,
    /// The workflow every run runs, when set.
    pub workflow: RefCell<Option<String>>,
}

impl RunWorktrees for FakeRuns {
    fn active(&self, _: &str, _: &App) -> Option<(RunId, PathBuf)> {
        self.asked.set(self.asked.get() + 1);
        self.active.borrow().clone()
    }

    fn last_ended(&self, _: &str, _: &App) -> Option<(RunId, PathBuf)> {
        self.ended.borrow().clone()
    }

    fn task_of(&self, _: &str, _: &App) -> Option<String> {
        self.task.borrow().clone().flatten()
    }

    fn branch_worktree(&self, _: &str, _: &str, _: u32, _: &App) -> Option<PathBuf> {
        self.branch.borrow().clone()
    }

    fn project_run(&self, _: &str, _: &App) -> Option<ProjectRunTree> {
        self.project_run.borrow().clone()
    }

    fn project_of_run(&self, _: &str, _: &App) -> Option<ProjectRepo> {
        self.placed.borrow().clone()
    }

    fn workflow_of(&self, _: &str, _: &App) -> Option<String> {
        self.workflow.borrow().clone()
    }
}
