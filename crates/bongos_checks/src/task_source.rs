//! What the engine needs to know about a task: its effective set of checks, its project, its
//! repository and the `worktree` of its file. The seam keeps the engine free of the work tree, so
//! a test supplies a task without one.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_checks_model::{EffectiveSet, effective_set};
use bongos_project_repo::{ProjectRepo, StateWriter};
use bongos_project_repo_model::DefinitionTree;
use bongos_work::{WorkSettings, WorkStore};
use bongos_work_model::derive::{self, State};
use gpui::App;
use settings::Settings as _;

use crate::definitions::named_sets;
use crate::pin::master_definitions;
use crate::settings::TaskChecksSettings;

/// The folder inside the scratch folder that holds the private indexes of tree keys.
pub(crate) const TREE_KEYS_FOLDER: &str = "tree-keys";

/// One task as the engine runs its checks.
#[derive(Clone)]
pub struct TaskChecks {
    pub task_id: String,
    /// How messages name the task.
    pub name: String,
    /// The task's own repository, as `work.repositories` names it.
    pub repo: Option<String>,
    /// The `worktree` field of the task's file.
    pub worktree: Option<PathBuf>,
    pub set: EffectiveSet,
    pub project: ProjectRepo,
    /// The task's base branch.
    pub base_branch: Option<String>,
    /// The task's output folder.
    pub output_dir: PathBuf,
    /// Where the private indexes of tree keys go.
    pub index_dir: PathBuf,
    /// The primary checkouts of the configured code repositories: a task's trees are trusted
    /// only as linked worktrees of one of them (see [`crate::task_git`]).
    pub code_repositories: Vec<PathBuf>,
    /// The writer the task's checks state goes to instead of the project's: a branch job's
    /// throwaway store. `None` for a task of the Work tree.
    pub state: Option<Arc<StateWriter>>,
}

impl TaskChecks {
    /// The writer of the task's checks state: [`Self::state`] when set, else the project's.
    pub fn writer(&self) -> Option<Arc<StateWriter>> {
        if let Some(state) = &self.state {
            return Some(state.clone());
        }
        self.project.state()?.writer().cloned()
    }
}

/// Finds a task's checks context.
pub trait TaskSource: 'static {
    /// The task, or `None` when it is unknown or has no project repository.
    fn task(&self, task_id: &str, cx: &App) -> Option<TaskChecks>;

    /// The ids of the tasks that are Done or cancelled now, for the question of which child of
    /// a group would carry its closing checks. None by default.
    fn done_tasks(&self, cx: &App) -> HashSet<String> {
        let _ = cx;
        HashSet::new()
    }

    /// The primary checkout of the code repository `name` (as `work.repositories` names it),
    /// whose object store holds the trees of the tasks in it. None by default.
    fn code_repository(&self, name: &str, cx: &App) -> Option<PathBuf> {
        let _ = (name, cx);
        None
    }

    /// The primary checkouts of every configured code repository. None by default.
    fn code_repositories(&self, cx: &App) -> Vec<PathBuf> {
        let _ = cx;
        Vec::new()
    }

    /// The open project repository whose id is `project_id`, for a check a landing asks for.
    /// None by default.
    fn project(&self, project_id: &str, cx: &App) -> Option<ProjectRepo> {
        let _ = (project_id, cx);
        None
    }

    /// Every open project repository. None by default.
    fn projects(&self, cx: &App) -> Vec<ProjectRepo> {
        let _ = cx;
        Vec::new()
    }

    /// The open project repository of the project task `task_id`; `None` when it is unknown or
    /// its repository is not open. None by default.
    fn project_of_task(&self, task_id: &str, cx: &App) -> Option<ProjectRepo> {
        let _ = (task_id, cx);
        None
    }

    /// The name `work.repositories` gives the code repository whose primary checkout is `path`.
    /// None by default.
    fn repository_name(&self, path: &Path, cx: &App) -> Option<String> {
        let _ = (path, cx);
        None
    }
}

/// [`TaskSource`] over the Work tree and the open project repositories.
pub struct WorkTaskSource;

impl TaskSource for WorkTaskSource {
    fn task(&self, task_id: &str, cx: &App) -> Option<TaskChecks> {
        let tree = WorkStore::global(cx)?.read(cx).snapshot()?;
        let task = tree.task_by_id(task_id)?;
        let file = task.file.as_ref()?;
        let project = bongos_work::project_repo_of(task, cx)?;
        let set = effective_set_of(&project, task_id, &|id| {
            tree.task_by_id(id).is_some_and(|other| {
                matches!(derive::state(other, &tree), State::Done | State::Cancelled)
            })
        })?;
        let repo = bongos_work::repositories_engine::resolve_repository(
            &tree,
            task_id,
            &bongos_work::repositories_engine::RepositorySource::all(cx),
        )
        .map(|repository| repository.name.clone());
        let settings = TaskChecksSettings::get_global(cx);
        Some(TaskChecks {
            task_id: task_id.to_string(),
            name: task.named_goal(),
            repo,
            worktree: file.worktree.as_deref().map(PathBuf::from),
            set,
            base_branch: file.base.clone(),
            output_dir: settings.output_folder(&project.location().files, task_id),
            index_dir: settings.scratch_folder().join(TREE_KEYS_FOLDER),
            code_repositories: self.code_repositories(cx),
            project,
            state: None,
        })
    }

    fn done_tasks(&self, cx: &App) -> HashSet<String> {
        let Some(tree) = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot()) else {
            return HashSet::new();
        };
        tree.tasks()
            .into_iter()
            .filter(|task| matches!(derive::state(task, &tree), State::Done | State::Cancelled))
            .filter_map(|task| task.id().map(str::to_string))
            .collect()
    }

    fn code_repository(&self, name: &str, cx: &App) -> Option<PathBuf> {
        let repository = bongos_work::repositories_engine::RepositorySource::resolve(name, cx)?;
        Some(bongos_work::worktrees_engine::expand_home(&repository.path))
    }

    fn code_repositories(&self, cx: &App) -> Vec<PathBuf> {
        WorkSettings::try_get(cx)
            .map(|_| {
                bongos_work::repositories_engine::RepositorySource::checked_out(cx)
                    .iter()
                    .map(|repository| bongos_work::worktrees_engine::expand_home(&repository.path))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn project(&self, project_id: &str, cx: &App) -> Option<ProjectRepo> {
        cx.try_global::<bongos_work::project_repos::OpenProjectRepos>()?
            .list()
            .into_iter()
            .map(|loaded| loaded.repo().clone())
            .find(|repo| repo.location().id == project_id)
    }

    fn projects(&self, cx: &App) -> Vec<ProjectRepo> {
        cx.try_global::<bongos_work::project_repos::OpenProjectRepos>()
            .map(|open| {
                open.list()
                    .into_iter()
                    .map(|loaded| loaded.repo().clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn project_of_task(&self, task_id: &str, cx: &App) -> Option<ProjectRepo> {
        let tree = WorkStore::global(cx)?.read(cx).snapshot()?;
        bongos_work::project_repo_of(tree.task_by_id(task_id)?, cx)
    }

    fn repository_name(&self, path: &Path, cx: &App) -> Option<String> {
        WorkSettings::try_get(cx)?;
        bongos_work::repositories_engine::RepositorySource::checked_out(cx)
            .into_iter()
            .find(|repository| bongos_work::worktrees_engine::expand_home(&repository.path) == path)
            .map(|repository| repository.name)
    }
}

/// The effective set of `task_id` in the master definitions of `project`, `done` saying which
/// tasks are Done or cancelled; `None` when they do not parse.
pub(crate) fn effective_set_of(
    project: &ProjectRepo,
    task_id: &str,
    done: &dyn Fn(&str) -> bool,
) -> Option<EffectiveSet> {
    effective_set_in(&master_definitions(project), task_id, done)
}

/// The effective set of `task_id` in the definitions at `definitions`; `None` when they do not
/// parse.
pub(crate) fn effective_set_in(
    definitions: &Path,
    task_id: &str,
    done: &dyn Fn(&str) -> bool,
) -> Option<EffectiveSet> {
    let tree = DefinitionTree::parse_dir(definitions).ok()?;
    Some(effective_set(
        task_id,
        &tree,
        &named_sets(definitions),
        done,
    ))
}
