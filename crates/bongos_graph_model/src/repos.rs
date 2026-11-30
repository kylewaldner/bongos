//! The code repositories of a task: `repositories` when it lists any (the first is the primary),
//! else the single `repository`, else none. When both are set, `repository` must name the first
//! entry of `repositories`. The work a start did in each repository after the primary is a
//! [`RepoWork`] row of the state store's `repos` namespace, keyed by [`repo_key`].

use std::path::PathBuf;

use bongos_work_model::TaskFile;
use serde::{Deserialize, Serialize};

/// The state store namespace of the [`RepoWork`] rows.
pub const REPOS_NAMESPACE: &str = "repos";

/// The repositories of `file`, the primary first.
pub fn task_repositories(file: &TaskFile) -> Vec<String> {
    repositories_of(file.repository.as_deref(), &file.repositories)
}

/// The repositories a task with `repository` and `repositories` works in, the primary first:
/// `repositories` when it is not empty, else `[repository]`, else none.
pub fn repositories_of(repository: Option<&str>, repositories: &[String]) -> Vec<String> {
    if !repositories.is_empty() {
        return repositories.to_vec();
    }
    repository.map(str::to_string).into_iter().collect()
}

/// What is wrong with how a task names its repositories, one line each: a `repository` that is
/// not the first of `repositories`, and a name `repositories` lists twice. Nothing when
/// `repositories` is empty.
pub fn naming_problems(repository: Option<&str>, repositories: &[String]) -> Vec<String> {
    let mut problems = Vec::new();
    if let (Some(repository), Some(first)) = (repository, repositories.first())
        && repository != first
    {
        problems.push(format!(
            "repository {repository} must be the first of repositories ({first})"
        ));
    }
    for (index, name) in repositories.iter().enumerate() {
        if repositories[..index].contains(name) {
            problems.push(format!("repositories names {name} twice"));
        }
    }
    problems
}

/// The key of the row of `repository` for the task `task_id`.
pub fn repo_key(task_id: &str, repository: &str) -> String {
    format!("{task_id}/{repository}")
}

/// What a start made in one repository of a task after the primary: the branch, what it was cut
/// from, and the worktree holding it (`None` for a start that cuts the branch alone).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoWork {
    pub branch: String,
    pub base: String,
    pub base_sha: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<PathBuf>,
}
