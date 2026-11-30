//! The repositories of a task run besides its primary one: where the task's own tree of each is
//! (its `repos` row, which the task's start recorded), and the variable that names a run's tree of
//! each to its nodes.

use bongos_graph_model::repos::{REPOS_NAMESPACE, RepoWork, repo_key, task_repositories};
use bongos_project_repo::ProjectRepo;
use bongos_work_model::store::Task;
use bongos_workflow_model::record::RepoTree;

use crate::lifecycle::{Refusal, RefusalKind, RunTree};

/// `BONGOS_WORKTREE_<REPO>`: the run's tree of the repository `repo`, the name upper-cased and
/// every character that is not an ASCII letter or digit replaced with `_`.
pub fn worktree_variable(repo: &str) -> String {
    let name: String = repo
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("{WORKTREE_VARIABLE_PREFIX}{name}")
}

/// What every [`worktree_variable`] starts with.
pub const WORKTREE_VARIABLE_PREFIX: &str = "BONGOS_WORKTREE_";

/// Refuses a task in several repositories two of whose names give one [`worktree_variable`]
/// (`my-app` and `my_app`), which could not name both trees to its nodes. A task in one
/// repository names no tree, so it always passes.
pub(crate) fn check_worktree_variables(names: &[String]) -> Result<(), Refusal> {
    if names.len() < 2 {
        return Ok(());
    }
    for (index, name) in names.iter().enumerate() {
        let variable = worktree_variable(name);
        if let Some(other) = names[..index]
            .iter()
            .find(|other| *other != name && worktree_variable(other) == variable)
        {
            return Err(Refusal::new(
                RefusalKind::BadRequest,
                format!(
                    "This task's repositories {other} and {name} would both name their tree \
                     {variable}, so a run could not tell them apart."
                ),
                "Rename one of the repositories so their names differ in more than punctuation \
                 or case.",
            ));
        }
    }
    Ok(())
}

/// The task's own tree of each of its repositories after the primary, with its branch there, from
/// the task's `repos` rows in its project's state; none for a task in one repository, and none for
/// a run that makes no fresh run worktree: a lane run takes each tree from its job (the request's
/// `trees`), and a snapshot run works in no repository. Refused when a further repository has no
/// row (the task was not started there), or its start cut the branch alone and made no worktree,
/// or the project's state is not open here.
pub(crate) fn task_repo_sources(
    task_id: &str,
    task: &Task,
    run_tree: &RunTree,
    project: Option<&ProjectRepo>,
) -> Result<Vec<RepoTree>, Refusal> {
    if !matches!(run_tree, RunTree::Fresh { .. }) {
        return Ok(Vec::new());
    }
    let Some(file) = task.file.as_ref() else {
        return Ok(Vec::new());
    };
    let names = task_repositories(file);
    if names.len() < 2 {
        return Ok(Vec::new());
    }
    let Some(state) = project.and_then(|project| project.state()) else {
        return Err(Refusal::new(
            RefusalKind::NoTaskWorktree,
            "This task works in several repositories, but this app does not hold its project's \
             state, so their worktrees are not known.",
            "Start it from the window that holds the project.",
        ));
    };
    sources_from_rows(task_id, &names[1..], |key| {
        state
            .read(|read| read.kv(REPOS_NAMESPACE).get(key))
            .map_err(|error| format!("{error:#}"))
    })
}

/// The task's branch in its further repository `repo`, from the task's `repos` row in the
/// project's state (which its start, a branch-only one included, wrote); `None` when the task has
/// no row there or the project's state is not open here.
pub fn task_repo_branch(project: &ProjectRepo, task_id: &str, repo: &str) -> Option<String> {
    let state = project.state()?;
    let value = state
        .read(|read| read.kv(REPOS_NAMESPACE).get(&repo_key(task_id, repo)))
        .ok()
        .flatten()?;
    branch_of_row(value)
}

/// The branch a `repos` row names; `None` for a row that does not read.
pub(crate) fn branch_of_row(value: toml::Value) -> Option<String> {
    let work: RepoWork = value.try_into().ok()?;
    Some(work.branch)
}

/// The task worktrees the starts of `project`'s tasks made in their repositories after the
/// primary, from every `repos` row with a worktree; none when the project's state is not open
/// here or does not read.
pub fn recorded_task_worktrees(project: &ProjectRepo) -> Vec<std::path::PathBuf> {
    let Some(state) = project.state() else {
        return Vec::new();
    };
    let rows = match state.read(|read| read.kv(REPOS_NAMESPACE).scan("")) {
        Ok(rows) => rows,
        Err(error) => {
            log::warn!("reading the task worktrees of the repos rows: {error:#}");
            return Vec::new();
        }
    };
    rows.into_iter()
        .filter_map(|(_, value)| value.try_into::<RepoWork>().ok()?.worktree)
        .collect()
}

/// [`task_repo_sources`] with the row of each key read by `row`.
pub(crate) fn sources_from_rows(
    task_id: &str,
    extra: &[String],
    row: impl Fn(&str) -> Result<Option<toml::Value>, String>,
) -> Result<Vec<RepoTree>, Refusal> {
    let mut sources = Vec::new();
    for name in extra {
        let key = repo_key(task_id, name);
        let value = row(&key).map_err(|error| {
            Refusal::new(
                RefusalKind::Io,
                format!("Reading the record of {name}: {error}"),
                "Try again.",
            )
        })?;
        let Some(value) = value else {
            return Err(Refusal::new(
                RefusalKind::NoTaskWorktree,
                format!("This task was not started in {name}."),
                "Start the task first (task: start).",
            ));
        };
        let work: RepoWork = value.try_into().map_err(|error| {
            Refusal::new(
                RefusalKind::Io,
                format!("The record of {name} does not read: {error}"),
                "Start the task again.",
            )
        })?;
        let Some(worktree) = work.worktree else {
            return Err(Refusal::new(
                RefusalKind::NoTaskWorktree,
                format!("This task has no worktree in {name}: its start cut the branch alone."),
                "Run it in a lane, or start it with a worktree.",
            ));
        };
        sources.push(RepoTree {
            repo: name.clone(),
            path: worktree,
            branch: work.branch,
            git_dir: None,
        });
    }
    Ok(sources)
}

#[cfg(test)]
#[path = "repo_trees_tests.rs"]
mod tests;
