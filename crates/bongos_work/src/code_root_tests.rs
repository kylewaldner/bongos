//! Where a task's code is: its worktree, else its repository, else nothing.

use std::path::{Path, PathBuf};

use bongos_work_model::store::{WorkTree, load};
use bongos_work_model::{Kind, ProjectFile, TaskFile, layout, serialize_project, serialize_task};
use tempfile::TempDir;

use crate::store_tests::{canonical, write};
use crate::{Repository, code_root};

fn repository(name: &str, path: &Path) -> Repository {
    Repository {
        name: name.to_string(),
        path: path.to_string_lossy().into_owned(),
        setup_command: None,
        merge_is_ship: true,
        deployments: true,
        branch_template: "{slug}".to_string(),
        worktree_root: None,
        url: None,
        default_branch: None,
        merge_method: None,
        token: None,
    }
}

fn task(dir: &Path, id: &str, repository: Option<&str>, worktree: Option<&Path>) {
    let mut file = TaskFile::new(id, Kind::PrShip);
    file.id = id.to_string();
    file.repository = repository.map(str::to_string);
    file.worktree = worktree.map(|path| path.to_string_lossy().into_owned());
    write(&layout::task_file(dir), &serialize_task(&file).unwrap());
}

struct Fixture {
    _temp: TempDir,
    tree: WorkTree,
    checkout: PathBuf,
    worktree: PathBuf,
    repositories: Vec<Repository>,
}

/// Project `p` names the repository `proj`, whose checkout exists. Its tasks: `started` has an
/// existing worktree, `gone` a worktree that no longer exists, `self` its own directory as its
/// worktree. Project `q` names a repository that is not in the list and holds `lost`.
fn fixture() -> Fixture {
    let temp = TempDir::new().unwrap();
    let base = canonical(&temp);
    let root = base.join("work");
    let checkout = base.join("checkout");
    let worktree = base.join("wt");
    std::fs::create_dir_all(&checkout).unwrap();
    std::fs::create_dir_all(&worktree).unwrap();

    let p = layout::project_dir(&root, "p");
    let mut project = ProjectFile::new("p");
    project.repositories = vec!["proj".to_string()];
    write(
        &layout::project_file(&p),
        &serialize_project(&project).unwrap(),
    );
    task(&p, "p-top", None, None);
    task(
        &layout::child_dir(&p, "started"),
        "started",
        None,
        Some(&worktree),
    );
    task(
        &layout::child_dir(&p, "gone"),
        "gone",
        None,
        Some(&base.join("missing")),
    );
    let own = layout::child_dir(&p, "self");
    task(&own, "self", Some("absent"), Some(&own));

    let q = layout::project_dir(&root, "q");
    let mut other = ProjectFile::new("q");
    other.repositories = vec!["nope".to_string()];
    write(
        &layout::project_file(&q),
        &serialize_project(&other).unwrap(),
    );
    task(&q, "q-top", None, None);
    task(&layout::child_dir(&q, "lost"), "lost", None, None);

    let tree = load(&root);
    assert!(tree.errors.is_empty(), "{:?}", tree.errors);
    Fixture {
        _temp: temp,
        tree,
        repositories: vec![repository("proj", &checkout)],
        checkout,
        worktree,
    }
}

#[test]
fn code_root_is_the_worktree_when_it_exists() {
    let f = fixture();
    assert_eq!(
        code_root(&f.tree, "started", &f.repositories),
        Some(f.worktree.clone())
    );
}

#[test]
fn code_root_falls_back_to_the_repository_checkout() {
    let f = fixture();
    assert_eq!(
        code_root(&f.tree, "gone", &f.repositories),
        Some(f.checkout.clone())
    );
}

#[test]
fn code_root_is_none_without_a_worktree_or_a_known_repository() {
    let f = fixture();
    assert_eq!(code_root(&f.tree, "lost", &f.repositories), None);
    assert_eq!(code_root(&f.tree, "nobody", &f.repositories), None);
    // A checkout that is not on disk is no root either.
    let missing = vec![repository("proj", &f.checkout.join("nope"))];
    assert_eq!(code_root(&f.tree, "gone", &missing), None);
}

#[test]
fn code_root_is_never_the_task_directory() {
    let f = fixture();
    let dir = f.tree.task_by_id("self").unwrap().dir.clone();
    assert!(dir.is_dir());
    assert_eq!(code_root(&f.tree, "self", &f.repositories), None);
    let pointing_home = vec![repository("absent", &dir)];
    assert_eq!(code_root(&f.tree, "self", &pointing_home), None);
}
