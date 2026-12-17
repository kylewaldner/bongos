//! Which repository a task belongs to, and what that decides: the kind a new task starts with and
//! whether merging its PR ships it. The commands that write `work.repositories` stay in
//! `repositories`.

use std::path::{Path, PathBuf};

use bongos_project_repo_model::{DeclaredRepository, declared_repositories};
use bongos_work_model::Kind;
use bongos_work_model::commands::{NewTask, Placement};
use bongos_work_model::rules::Place;
use bongos_work_model::store::{Task, WorkTree};
use bongos_work_model::worktree_path::preview;
use gpui::App;
use settings::Settings as _;

use crate::settings::{DEFAULT_BRANCH_TEMPLATE, Repository};
use crate::{WorkSettings, WorkStore};

/// The one source of repositories: what the open projects declare under `[code_repository.*]`
/// merged with this machine's `work.repositories`. A declaration supplies every field but the
/// checkout path and the worktree root; the machine entry of the same name supplies those. A
/// name the project does not declare is the machine entry as written. Under a runner label the
/// path of a declared repository is its clone in the state directory, whatever the machine says.
#[derive(Clone, Debug)]
pub struct RepositorySource {
    runner_label: Option<String>,
    state_dir: PathBuf,
}

impl gpui::Global for RepositorySource {}

impl RepositorySource {
    pub fn new(runner_label: Option<String>, state_dir: PathBuf) -> Self {
        Self {
            runner_label,
            state_dir,
        }
    }

    /// The source of the process: no runner label, the state directory of the app.
    fn process() -> Self {
        Self::new(None, paths::state_dir().clone())
    }

    /// Sets the runner label of this process (`None` is a machine with its own checkouts).
    pub fn set_runner_label(label: Option<String>, cx: &mut App) {
        let mut source = cx
            .try_global::<Self>()
            .cloned()
            .unwrap_or_else(Self::process);
        source.runner_label = label.filter(|label| !label.trim().is_empty());
        cx.set_global(source);
    }

    /// The runner label, when this process has one.
    pub fn runner_label(cx: &App) -> Option<String> {
        cx.try_global::<Self>()
            .and_then(|source| source.runner_label.clone())
    }

    /// Every repository: the machine's entries in order (merged with their declarations), then
    /// the declared ones this machine has no entry for.
    pub fn all(cx: &App) -> Vec<Repository> {
        let machine = &WorkSettings::get_global(cx).repositories;
        let declared = declared_in_open_projects(cx);
        match cx.try_global::<Self>() {
            Some(source) => source.merge(machine, &declared),
            None => Self::process().merge(machine, &declared),
        }
    }

    /// The repository called `name`.
    pub fn resolve(name: &str, cx: &App) -> Option<Repository> {
        Self::all(cx)
            .into_iter()
            .find(|repository| repository.name == name)
    }

    /// [`Self::all`] without the declared repositories that have no path here.
    pub fn checked_out(cx: &App) -> Vec<Repository> {
        let mut repositories = Self::all(cx);
        repositories.retain(Repository::has_path);
        repositories
    }

    /// The merge of `machine` with `declared`, which [`Self::all`] reads from the app.
    pub fn merge(
        &self,
        machine: &[Repository],
        declared: &[DeclaredRepository],
    ) -> Vec<Repository> {
        let derived = |name: &str| {
            self.runner_label.as_ref().map(|_| {
                self.state_dir
                    .join("repositories")
                    .join(name)
                    .to_string_lossy()
                    .into_owned()
            })
        };
        let declaration = |name: &str| declared.iter().find(|declared| declared.name == name);
        let mut merged: Vec<Repository> = machine
            .iter()
            .map(|entry| match declaration(&entry.name) {
                None => entry.clone(),
                Some(declared) => {
                    let path = derived(&entry.name).unwrap_or_else(|| entry.path.clone());
                    declared_repository(declared, path, entry.worktree_root.clone())
                }
            })
            .collect();
        for declared in declared {
            if merged.iter().any(|entry| entry.name == declared.name) {
                continue;
            }
            let path = derived(&declared.name).unwrap_or_default();
            merged.push(declared_repository(declared, path, None));
        }
        merged
    }
}

fn declared_repository(
    declared: &DeclaredRepository,
    path: String,
    worktree_root: Option<String>,
) -> Repository {
    Repository {
        name: declared.name.clone(),
        path,
        setup_command: declared.setup_command.clone(),
        merge_is_ship: declared.merge_is_ship,
        deployments: declared.deployments,
        branch_template: declared
            .branch_template
            .clone()
            .unwrap_or_else(|| DEFAULT_BRANCH_TEMPLATE.to_string()),
        worktree_root,
        url: Some(declared.url.clone()),
        default_branch: declared.default_branch.clone(),
        merge_method: Some(declared.merge_method.clone()),
        token: declared.token.clone(),
    }
}

/// The code repositories the open projects declare, the first declaration of a name winning.
fn declared_in_open_projects(cx: &App) -> Vec<DeclaredRepository> {
    let mut declared: Vec<DeclaredRepository> = Vec::new();
    for loaded in crate::project_repos::open_repos(cx) {
        let Some(project) = loaded.definitions().project.clone() else {
            continue;
        };
        for next in declared_repositories(&project) {
            if !declared.iter().any(|known| known.name == next.name) {
                declared.push(next);
            }
        }
    }
    declared
}

/// The repository of the task with `id`, from the `work.repositories` list. The name comes from
/// the task's own `repository` field, else the nearest ancestor's, else the project's (when the
/// project names exactly one). `None` when no level names one, when the name is not in the list,
/// or when no task has the id.
pub fn resolve_repository<'a>(
    tree: &WorkTree,
    id: &str,
    repositories: &'a [Repository],
) -> Option<&'a Repository> {
    let place = Place::locate(tree, id).ok()?;
    let name = place.repository(place.task.file.as_ref()?)?;
    find_repository(repositories, &name)
}

/// Whether merging the PR of `task` completes its ships todo: the task's own `merge_is_ship`
/// when set, else the value of its repository, else true (the repository default).
pub fn merge_is_ship(task: &Task, cx: &App) -> bool {
    if let Some(own) = task.file.as_ref().and_then(|file| file.merge_is_ship) {
        return own;
    }
    let tree = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot());
    let repositories = RepositorySource::all(cx);
    let repository = tree
        .as_deref()
        .zip(task.id())
        .and_then(|(tree, id)| resolve_repository(tree, id, &repositories));
    repository.is_none_or(|repository| repository.merge_is_ship)
}

/// The entry of `repositories` called `name`.
pub fn find_repository<'a>(repositories: &'a [Repository], name: &str) -> Option<&'a Repository> {
    repositories
        .iter()
        .find(|repository| repository.name == name)
}

/// The kind a new task defaults to when that differs from the model's own default: `pr-merge`
/// for a task in a repository without deployments. A child under `parent` is in the repository
/// `parent` resolves to unless `new` names one; a one-off names none.
pub fn default_kind(
    tree: &WorkTree,
    placement: &Placement,
    new: &NewTask,
    repositories: &[Repository],
) -> Option<Kind> {
    let repository = match (&new.repository, placement) {
        (Some(name), _) => find_repository(repositories, name),
        (None, Placement::Under(parent)) => resolve_repository(tree, parent, repositories),
        (None, Placement::OneOff { .. }) => None,
    }?;
    (!repository.deployments).then_some(Kind::PrMerge)
}

/// The status line of `work: edit worktree root` for `text` typed as the root of `repository`:
/// the template error as the parser words it, or where new worktrees would go. Empty text falls
/// back to `default_root`, then to the central directory `central`.
#[doc(hidden)]
pub fn worktree_root_status(
    text: &str,
    repository: &Repository,
    default_root: Option<&str>,
    home: &Path,
    central: &Path,
) -> Result<String, String> {
    let template = if text.is_empty() {
        default_root
    } else {
        Some(text)
    };
    let applies = |preview: String| {
        format!("Applies to tasks started from now on; new worktrees go to {preview}")
    };
    match preview(
        template,
        &repository.name,
        Path::new(&repository.path),
        home,
        central,
    ) {
        Ok(preview) => Ok(applies(preview)),
        Err(error) if !text.is_empty() => Err(error.to_string()),
        // Clearing is always allowed, even while the default root it falls back to is invalid.
        Err(error) => Ok(format!(
            "Clears the worktree root; the default one has a problem: {error}"
        )),
    }
}

#[cfg(test)]
#[path = "repositories_engine_tests.rs"]
mod tests;
