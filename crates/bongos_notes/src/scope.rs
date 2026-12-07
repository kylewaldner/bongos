//! The scopes a note command can work on: the focused task and its project.

use std::path::PathBuf;

use bongos_emacs_model::prefix_arg::PrefixArg;
use bongos_work_model::activity::is_closed;
use bongos_work_model::layout::NOTES_DIR;
use bongos_work_model::store::{Project, Task, WorkTree};

/// What a note command says when `C-u` asks for the project of a task that has none.
pub const NO_PROJECT_MESSAGE: &str = "This task is in no project.";

/// Whether a scope is a task (leaf or group) or a project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeKind {
    Task,
    Project,
}

/// One place notes live.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub kind: ScopeKind,
    /// The notes directory: `<task or project dir>/notes`.
    pub directory: PathBuf,
    /// The task id, or the project id (its slug when the project file has no id).
    pub id: String,
    pub title: String,
    /// Whether the task or project can be written to.
    pub writable: bool,
    /// A closed task or an archived project.
    pub archived: bool,
}

/// The scopes found for a focus, and the ones a prefix argument picks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scopes {
    /// The focused task, when there is one and it is not a project top group.
    pub task: Option<Scope>,
    /// The project of the focused task; with no focus, every project.
    pub projects: Vec<Scope>,
    /// What the prefix argument picks. Empty when `error` is set.
    pub chosen: Vec<Scope>,
    /// Why nothing was chosen.
    pub error: Option<&'static str>,
}

fn project_scope(project: &Project, tree: &WorkTree) -> Scope {
    let top = &project.task;
    let archived = project.file.as_ref().is_some_and(|file| file.archived) || is_closed(top, tree);
    Scope {
        kind: ScopeKind::Project,
        directory: top.dir.join(NOTES_DIR),
        id: project
            .file
            .as_ref()
            .and_then(|file| file.id.clone())
            .unwrap_or_else(|| project.slug.clone()),
        title: if top.goal().is_empty() {
            project.slug.clone()
        } else {
            top.goal().to_string()
        },
        writable: top.check_writable().is_ok(),
        archived,
    }
}

fn task_scope(task: &Task, tree: &WorkTree) -> Scope {
    Scope {
        kind: ScopeKind::Task,
        directory: task.dir.join(NOTES_DIR),
        id: task.id().unwrap_or_default().to_string(),
        title: task.goal().to_string(),
        writable: task.check_writable().is_ok(),
        archived: is_closed(task, tree),
    }
}

/// The scope whose notes live in the directory of `task`: its project for a project's top group,
/// the task itself otherwise.
pub fn scope_of(task: &Task, tree: &WorkTree) -> Scope {
    match tree
        .projects
        .iter()
        .find(|project| project.task.dir == task.dir)
    {
        Some(project) => project_scope(project, tree),
        None => task_scope(task, tree),
    }
}

/// The scopes for the task `focus_id` (`None` for no focused task) and the ones `prefix` picks.
///
/// No prefix picks the task scope; `C-u` picks the project scope. `C-u C-u` (16) picks the
/// project scope too, since a note has only a task and a project to live in. A focused project
/// top group is one scope, the project, whatever the prefix. With no focused task every
/// project's scope is chosen, archived ones included and marked.
pub fn resolve(tree: &WorkTree, focus_id: Option<&str>, prefix: Option<PrefixArg>) -> Scopes {
    let focused = focus_id.and_then(|id| tree.task_by_id(id));
    let Some(task) = focused else {
        let projects: Vec<Scope> = tree
            .projects
            .iter()
            .map(|project| project_scope(project, tree))
            .collect();
        return Scopes {
            task: None,
            chosen: projects.clone(),
            projects,
            error: None,
        };
    };
    let id = task.id().unwrap_or_default();
    let project = tree.projects.iter().find(|project| {
        project
            .task
            .id()
            .is_some_and(|top| tree.is_ancestor(top, id))
    });
    let project_scopes: Vec<Scope> = project
        .map(|p| project_scope(p, tree))
        .into_iter()
        .collect();
    if project.is_some_and(|project| project.task.dir == task.dir) {
        return Scopes {
            task: None,
            chosen: project_scopes.clone(),
            projects: project_scopes,
            error: None,
        };
    }
    let task_scope = task_scope(task, tree);
    let wants_project = prefix.is_some_and(|prefix| prefix.has_value());
    let (chosen, error) = match (wants_project, project_scopes.first()) {
        (false, _) => (vec![task_scope.clone()], None),
        (true, Some(project)) => (vec![project.clone()], None),
        (true, None) => (Vec::new(), Some(NO_PROJECT_MESSAGE)),
    };
    Scopes {
        task: Some(task_scope),
        projects: project_scopes,
        chosen,
        error,
    }
}
