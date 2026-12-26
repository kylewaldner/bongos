//! The label of a checkout directory: the main checkout of a repository, or the worktree of a task.
//!
//! Matching is by path equality only, with no file system access: no canonicalizing, no symlink
//! resolution and no trailing-slash tolerance beyond what [`Path`] equality gives. A task's
//! `worktree` is used as written when absolute, and joined to the task's directory when relative.

use std::path::{Path, PathBuf};

use bongos_work_model::rules::Place;
use bongos_work_model::store::{Project, WorkTree};
use gpui::SharedString;

use crate::names::project_name;

/// A repository of the project, as the caller knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoRef {
    /// The name the project and its tasks use for the repository.
    pub name: String,
    /// The path of the repository's main checkout.
    pub path: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckoutKind {
    MainCheckout,
    Worktree,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckoutLabel {
    pub kind: CheckoutKind,
    pub text: SharedString,
}

/// Labels `path` when it is the main checkout of one of `repos` or the worktree of a task, else
/// `None`. `slug` narrows the search to one project; without it every project of `tree` is tried,
/// and a main checkout is attributed to the first project that lists the repository.
///
/// Main checkout: `<project> / <repo> (main checkout)`. Worktree:
/// `<project> / <repo> / task: <task slug> (worktree)`, where `<repo>` is the task's repository
/// (its own, else its group's, else the project's only one). The project is named by
/// [`project_name`], so an id never shows.
pub fn checkout_label(
    path: &Path,
    slug: Option<&str>,
    tree: &WorkTree,
    repos: &[RepoRef],
) -> Option<CheckoutLabel> {
    let projects = || {
        tree.projects
            .iter()
            .filter(move |project| slug.is_none_or(|slug| project.slug == slug))
    };

    if let Some(repo) = repos.iter().find(|repo| repo.path == path) {
        let project = projects()
            .find(|project| lists_repository(project, &repo.name))
            .or_else(|| slug.and_then(|_| projects().next()))?;
        return Some(CheckoutLabel {
            kind: CheckoutKind::MainCheckout,
            text: format!("{} / {} (main checkout)", project_name(project), repo.name).into(),
        });
    }

    for project in projects() {
        for task in project.task.walk() {
            let Some(file) = task.file.as_ref() else {
                continue;
            };
            let Some(worktree) = file.worktree.as_deref() else {
                continue;
            };
            if task.dir.join(worktree) != path {
                continue;
            }
            let repo = Place::locate(tree, &file.id)
                .ok()
                .and_then(|place| place.repository(file));
            let text = match repo {
                Some(repo) => format!(
                    "{} / {} / task: {} (worktree)",
                    project_name(project),
                    repo,
                    task.slug
                ),
                None => format!("{} / task: {} (worktree)", project_name(project), task.slug),
            };
            return Some(CheckoutLabel {
                kind: CheckoutKind::Worktree,
                text: text.into(),
            });
        }
    }
    None
}

fn lists_repository(project: &Project, name: &str) -> bool {
    project
        .file
        .as_ref()
        .is_some_and(|file| file.repositories.iter().any(|repo| repo == name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::names::test_support::{UUID, project};
    use bongos_work_model::fixtures;

    fn tree_with_worktree() -> WorkTree {
        let mut leaf = fixtures::pr_ship("fix-it");
        fixtures::file_mut(&mut leaf).worktree = Some("/wt/fix-it".to_string());
        fixtures::file_mut(&mut leaf).repository = Some("app".to_string());
        let mut project = project("alpha", "Alpha Project", &["app"]);
        project.task.children = vec![leaf];
        fixtures::place(&mut project.task, Path::new("/w/projects"));
        WorkTree {
            root: PathBuf::from("/w"),
            projects: vec![project],
            ..WorkTree::default()
        }
    }

    #[test]
    fn main_checkout_and_worktree_labels_differ() {
        let tree = tree_with_worktree();
        let repos = [RepoRef {
            name: "app".to_string(),
            path: PathBuf::from("/src/app"),
        }];
        let main = checkout_label(Path::new("/src/app"), None, &tree, &repos).unwrap();
        let worktree =
            checkout_label(Path::new("/wt/fix-it"), Some("alpha"), &tree, &repos).unwrap();
        assert_eq!(main.kind, CheckoutKind::MainCheckout);
        assert_eq!(main.text.as_ref(), "Alpha Project / app (main checkout)");
        assert_eq!(worktree.kind, CheckoutKind::Worktree);
        assert_eq!(
            worktree.text.as_ref(),
            "Alpha Project / app / task: fix-it (worktree)"
        );
        assert_ne!(main.text, worktree.text);
        assert_ne!(main.kind, worktree.kind);
        assert!(!main.text.contains(UUID) && !worktree.text.contains(UUID));
        assert_eq!(
            checkout_label(Path::new("/elsewhere"), None, &tree, &repos),
            None
        );
        assert_eq!(
            checkout_label(Path::new("/wt/fix-it"), Some("other"), &tree, &repos),
            None
        );
    }
}
