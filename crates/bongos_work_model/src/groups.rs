//! Branch-owning task groups: a group that declares a `[group_branch]` owns one branch for its
//! children.

use crate::error::{Error, ErrorKind, Result};
use crate::store::{Task, WorkTree};
use crate::{GroupBranch, LandingMode, ProjectFile};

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

/// The group defaults a project's `[task_groups]` table declares; every field is optional.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProjectGroupDefaults {
    pub landing: Option<LandingMode>,
    pub landing_retries: Option<u32>,
    pub update_when_behind: Option<u32>,
}

/// The group defaults of the user's settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserGroupDefaults {
    pub landing: LandingMode,
    pub retries: u32,
    pub behind: u32,
}

/// What a group branch follows: how it lands, how often landing is retried and how far behind
/// its base it may fall before it is updated (0 never updates it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupPolicy {
    pub landing: LandingMode,
    pub retries: u32,
    pub behind: u32,
}

/// Reads the optional `[task_groups]` table of `project.toml`. A value of the wrong type or an
/// unknown `landing` is an error to report, never a panic.
pub fn project_defaults(project: &ProjectFile) -> Result<ProjectGroupDefaults> {
    let Some(table) = project.extra.get("task_groups") else {
        return Ok(ProjectGroupDefaults::default());
    };
    let table = table
        .as_table()
        .ok_or_else(|| invalid("`task_groups` must be a table"))?;
    let landing = match table.get("landing") {
        None => None,
        Some(value) => match value.as_str() {
            Some("direct") => Some(LandingMode::Direct),
            Some("pull-request") => Some(LandingMode::PullRequest),
            _ => {
                return Err(invalid(
                    "`task_groups.landing` must be \"direct\" or \"pull-request\"",
                ));
            }
        },
    };
    Ok(ProjectGroupDefaults {
        landing,
        landing_retries: count(table, "landing_retries")?,
        update_when_behind: count(table, "update_when_behind")?,
    })
}

fn count(table: &toml::Table, key: &str) -> Result<Option<u32>> {
    match table.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_integer()
            .and_then(|number| u32::try_from(number).ok())
            .map(Some)
            .ok_or_else(|| invalid(&format!("`task_groups.{key}` must be a whole number"))),
    }
}

fn invalid(message: &str) -> Error {
    Error::new(ErrorKind::Syntax(message.to_string()))
}

/// Resolves a group's policy: the group's own value, else the project's, else the user's. A
/// group's `update_when_behind = false` turns updating off (0); `true` follows the project and
/// user threshold.
pub fn policy(
    group: &GroupBranch,
    project: &ProjectGroupDefaults,
    user: &UserGroupDefaults,
) -> GroupPolicy {
    let threshold = project.update_when_behind.unwrap_or(user.behind);
    GroupPolicy {
        landing: group.landing.or(project.landing).unwrap_or(user.landing),
        retries: group
            .landing_retries
            .or(project.landing_retries)
            .unwrap_or(user.retries),
        behind: match group.update_when_behind {
            Some(false) => 0,
            _ => threshold,
        },
    }
}
