//! The rows of the repositories list of a project: each repository the project file lists or the
//! caller declares, whether its path is usable, what it has checked out and how many task
//! worktrees belong to it.

use std::path::{Path, PathBuf};

use bongos_work_model::rules::Place;
use bongos_work_model::store::{Project, WorkTree};
use gpui::SharedString;

use crate::empty::no_repositories_text;
use crate::git_head::{self, Head};

/// Why a repository's path cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    Ok,
    /// No path is known for the name.
    NoPath,
    /// The path does not exist.
    Missing,
    /// The path exists but is not a git repository.
    NotGit,
}

/// A repository the caller declares, with its path when it has one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclaredRepo {
    pub name: String,
    pub path: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowKind {
    Repository,
    /// The single row of a project with no repository.
    NoRepository,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepositoryRow {
    pub kind: RowKind,
    /// `None` on the `NoRepository` row.
    pub name: Option<String>,
    pub path: Option<PathBuf>,
    pub problem: Problem,
    pub head: Head,
    /// The number of tasks of the project with a worktree in this repository.
    pub worktrees: usize,
}

impl RepositoryRow {
    pub fn no_repository() -> Self {
        Self {
            kind: RowKind::NoRepository,
            name: None,
            path: None,
            problem: Problem::NoPath,
            head: Head::Unknown,
            worktrees: 0,
        }
    }

    /// The text of the `NoRepository` row, `None` on any other.
    pub fn no_repository_text(&self) -> Option<SharedString> {
        (self.kind == RowKind::NoRepository).then(no_repositories_text)
    }
}

/// The `[code_repository.<name>]` tables of `project`, as names with no path of their own (a
/// declaration holds a url, so the path comes from the repository settings).
pub fn declared_of(project: &Project) -> Vec<DeclaredRepo> {
    project
        .file
        .as_ref()
        .map(|file| {
            bongos_project_repo_model::declared_repositories(file)
                .into_iter()
                .map(|repo| DeclaredRepo {
                    name: repo.name,
                    path: None,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The rows of `project`: the names its file lists, then the declared names not yet seen, each once.
/// A path is the declaration's, else `find(name)`. The paths are probed on the file system; the
/// head is read only for a repository whose problem is [`Problem::Ok`].
pub fn repository_rows(
    project: &Project,
    tree: &WorkTree,
    declared: &[DeclaredRepo],
    find: &dyn Fn(&str) -> Option<PathBuf>,
) -> Vec<RepositoryRow> {
    let listed = project
        .file
        .as_ref()
        .map(|file| file.repositories.as_slice())
        .unwrap_or_default();
    let mut names: Vec<&str> = Vec::new();
    for name in listed
        .iter()
        .map(String::as_str)
        .chain(declared.iter().map(|repo| repo.name.as_str()))
    {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    if names.is_empty() {
        return vec![RepositoryRow::no_repository()];
    }

    let task_repositories = task_worktree_repositories(project, tree);
    names
        .into_iter()
        .map(|name| {
            let path = declared
                .iter()
                .find(|repo| repo.name == name)
                .and_then(|repo| repo.path.clone())
                .or_else(|| find(name));
            let problem = match path.as_deref() {
                None => Problem::NoPath,
                Some(path) => probe(path),
            };
            let head = match (problem, path.as_deref()) {
                (Problem::Ok, Some(path)) => git_head::read(path),
                _ => Head::Unknown,
            };
            RepositoryRow {
                kind: RowKind::Repository,
                name: Some(name.to_string()),
                path,
                problem,
                head,
                worktrees: task_repositories
                    .iter()
                    .filter(|repo| repo.as_deref() == Some(name))
                    .count(),
            }
        })
        .collect()
}

fn probe(path: &Path) -> Problem {
    match bongos_setup_model::git_check(path) {
        Ok(()) => Problem::Ok,
        Err(bongos_setup_model::PathProblem::NotFound) => Problem::Missing,
        Err(_) => Problem::NotGit,
    }
}

/// The repository name of each task of `project` that has a worktree.
fn task_worktree_repositories(project: &Project, tree: &WorkTree) -> Vec<Option<String>> {
    project
        .task
        .walk()
        .into_iter()
        .filter_map(|task| {
            let file = task.file.as_ref()?;
            file.worktree.as_ref()?;
            Some(
                Place::locate(tree, &file.id)
                    .ok()
                    .and_then(|place| place.repository(file)),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::names::test_support::project;
    use tempfile::TempDir;

    fn tree() -> WorkTree {
        WorkTree::default()
    }

    fn rows_for(listed: &[&str], declared: &[DeclaredRepo]) -> Vec<RepositoryRow> {
        repository_rows(
            &project("alpha", "Alpha", listed),
            &tree(),
            declared,
            &|_| None,
        )
    }

    fn declare(name: &str, path: &Path) -> DeclaredRepo {
        DeclaredRepo {
            name: name.to_string(),
            path: Some(path.to_path_buf()),
        }
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn good_repository_shows_its_branch() {
        let dir = TempDir::new().unwrap();
        write(&dir.path().join(".git/HEAD"), "ref: refs/heads/main\n");
        let rows = rows_for(&["app"], &[declare("app", dir.path())]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name.as_deref(), Some("app"));
        assert_eq!(rows[0].problem, Problem::Ok);
        assert_eq!(rows[0].head, Head::Branch("main".into()));
    }

    #[test]
    fn detached_head_shows_the_short_sha() {
        let dir = TempDir::new().unwrap();
        write(
            &dir.path().join(".git/HEAD"),
            "0123456789abcdef0123456789abcdef01234567\n",
        );
        let rows = rows_for(&["app"], &[declare("app", dir.path())]);
        assert_eq!(rows[0].problem, Problem::Ok);
        assert_eq!(rows[0].head, Head::Detached("0123456".into()));
    }

    #[test]
    fn git_file_worktree_follows_its_gitdir() {
        let dir = TempDir::new().unwrap();
        let checkout = dir.path().join("wt");
        std::fs::create_dir_all(&checkout).unwrap();
        write(&checkout.join(".git"), "gitdir: ../x\n");
        write(&dir.path().join("x/HEAD"), "ref: refs/heads/topic/one\n");
        let rows = rows_for(&["app"], &[declare("app", &checkout)]);
        assert_eq!(rows[0].problem, Problem::Ok);
        assert_eq!(rows[0].head, Head::Branch("topic/one".into()));
    }

    #[test]
    fn missing_path_is_a_problem() {
        let dir = TempDir::new().unwrap();
        let rows = rows_for(&["app"], &[declare("app", &dir.path().join("gone"))]);
        assert_eq!(rows[0].problem, Problem::Missing);
        assert_eq!(rows[0].head, Head::Unknown);
    }

    #[test]
    fn plain_directory_is_not_git() {
        let dir = TempDir::new().unwrap();
        let rows = rows_for(&["app"], &[declare("app", dir.path())]);
        assert_eq!(rows[0].problem, Problem::NotGit);
        assert_eq!(rows[0].head, Head::Unknown);
    }

    #[test]
    fn worktree_count_counts_tasks_with_a_worktree_in_that_repository() {
        use bongos_work_model::fixtures;

        let mut leaves = Vec::new();
        for (name, repository, worktree) in [
            ("one", "app", true),
            ("two", "app", true),
            ("three", "lib", true),
            ("four", "app", false),
        ] {
            let mut leaf = fixtures::pr_ship(name);
            fixtures::file_mut(&mut leaf).repository = Some(repository.to_string());
            fixtures::file_mut(&mut leaf).worktree = worktree.then(|| format!("/wt/{name}"));
            leaves.push(leaf);
        }
        let mut project = project("alpha", "Alpha", &["app", "lib"]);
        project.task.children = leaves;
        fixtures::place(&mut project.task, Path::new("/w/projects"));
        let tree = WorkTree {
            root: PathBuf::from("/w"),
            projects: vec![project.clone()],
            ..WorkTree::default()
        };
        let rows = repository_rows(&project, &tree, &[], &|_| None);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name.as_deref(), Some("app"));
        assert_eq!(rows[0].worktrees, 2);
        assert_eq!(rows[1].name.as_deref(), Some("lib"));
        assert_eq!(rows[1].worktrees, 1);
    }

    #[test]
    fn project_with_none_has_the_no_repository_row() {
        let rows = rows_for(&[], &[]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, RowKind::NoRepository);
        assert_eq!(rows[0].name, None);
        assert_eq!(
            rows[0].no_repository_text().as_deref(),
            Some("no repository: press `a` to add one")
        );
    }

    #[test]
    fn declared_and_listed_names_appear_once_in_file_order() {
        let dir = TempDir::new().unwrap();
        write(&dir.path().join(".git/HEAD"), "ref: refs/heads/main\n");
        let declared = [
            declare("zeta", dir.path()),
            declare("app", dir.path()),
            DeclaredRepo {
                name: "extra".to_string(),
                path: None,
            },
        ];
        let rows = rows_for(&["app", "zeta"], &declared);
        let names: Vec<_> = rows.iter().map(|row| row.name.as_deref()).collect();
        assert_eq!(names, [Some("app"), Some("zeta"), Some("extra")]);
        assert_eq!(rows[2].problem, Problem::NoPath);
    }

    #[test]
    fn a_table_only_repository_gets_a_row_from_the_project_file() {
        let mut project = project("alpha", "Alpha", &["app"]);
        let file = bongos_work_model::parse_project(
            "schema = 1\nid = \"p\"\ntitle = \"Alpha\"\nrepositories = [\"app\"]\n\n[code_repository.docs]\nurl = \"https://example.test/docs.git\"\n",
        )
        .expect("a project file");
        project.file = Some(file);
        let declared = declared_of(&project);
        assert_eq!(
            declared,
            [DeclaredRepo {
                name: "docs".to_string(),
                path: None
            }]
        );
        let rows = repository_rows(&project, &tree(), &declared, &|_| None);
        let names: Vec<_> = rows.iter().map(|row| row.name.as_deref()).collect();
        assert_eq!(names, [Some("app"), Some("docs")]);
    }
}
