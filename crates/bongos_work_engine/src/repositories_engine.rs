//! Which repository a task belongs to, and what that decides: the kind a new task starts with and
//! whether merging its PR ships it. The commands that write `work.repositories` stay in
//! `repositories`.

use std::path::Path;

use bongos_work_model::Kind;
use bongos_work_model::commands::{NewTask, Placement};
use bongos_work_model::rules::Place;
use bongos_work_model::store::{Task, WorkTree};
use bongos_work_model::worktree_path::preview;
use gpui::App;
use settings::Settings as _;

use crate::settings::Repository;
use crate::{WorkSettings, WorkStore};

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
    let repository = tree.as_deref().zip(task.id()).and_then(|(tree, id)| {
        resolve_repository(tree, id, &WorkSettings::get_global(cx).repositories)
    });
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
