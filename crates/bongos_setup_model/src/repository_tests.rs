use super::repository::*;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn canon(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap()
}

fn git_repo(parent: &Path, name: &str) -> PathBuf {
    let dir = parent.join(name);
    fs::create_dir_all(dir.join(".git")).unwrap();
    dir
}

fn entry(name: &str, path: &Path) -> ExistingEntry {
    ExistingEntry {
        name: name.into(),
        path: path.to_path_buf(),
    }
}

#[test]
fn tilde_and_relative_inputs_become_absolute() {
    let dir = TempDir::new().unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(home.join("proj")).unwrap();
    let from_tilde = normalize("  ~/proj ", &home, dir.path()).unwrap();
    assert_eq!(from_tilde, canon(&home.join("proj")));
    let relative = normalize("home/proj", &home, dir.path()).unwrap();
    assert_eq!(relative, from_tilde);
    assert_eq!(normalize("~", &home, dir.path()).unwrap(), canon(&home));
}

#[cfg(unix)]
#[test]
fn symlink_resolves_to_target() {
    let dir = TempDir::new().unwrap();
    let target = git_repo(dir.path(), "real");
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert_eq!(
        normalize("link", dir.path(), dir.path()).unwrap(),
        canon(&target)
    );
}

#[test]
fn missing_folder_is_not_found() {
    let dir = TempDir::new().unwrap();
    let error = normalize("nope", dir.path(), dir.path()).unwrap_err();
    assert_eq!(error, PathProblem::NotFound);
    assert_eq!(error.to_string(), "Folder not found");
}

#[test]
fn a_file_is_not_a_folder() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("f.txt");
    fs::write(&file, "x").unwrap();
    let error = git_check(&file).unwrap_err();
    assert_eq!(error, PathProblem::NotADirectory);
    assert_eq!(error.to_string(), "Not a folder");
}

#[test]
fn non_git_folder_is_refused() {
    let dir = TempDir::new().unwrap();
    let error = git_check(dir.path()).unwrap_err();
    assert_eq!(error, PathProblem::NotGit);
    assert_eq!(error.to_string(), "Not a git repository");
}

#[test]
fn git_dir_and_git_file_both_count() {
    let dir = TempDir::new().unwrap();
    let plain = git_repo(dir.path(), "a");
    assert_eq!(git_check(&plain), Ok(()));
    let worktree = dir.path().join("b");
    fs::create_dir_all(&worktree).unwrap();
    fs::write(worktree.join(".git"), "gitdir: /elsewhere").unwrap();
    assert_eq!(git_check(&worktree), Ok(()));
}

#[cfg(unix)]
#[test]
fn duplicate_through_symlink_is_refused_naming_existing() {
    let dir = TempDir::new().unwrap();
    let target = git_repo(dir.path(), "real");
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let existing = vec![entry("mine", &canon(&target))];
    let picked = normalize("link", dir.path(), dir.path()).unwrap();
    let refusal = plan_add(&existing, &picked).unwrap_err();
    assert_eq!(
        refusal,
        AddRefusal::Duplicate {
            name: "mine".into()
        }
    );
    assert_eq!(refusal.to_string(), "Already listed as mine");
}

#[test]
fn names_get_suffixes_when_taken() {
    let one = PathBuf::from("/a/app");
    let two = PathBuf::from("/b/app");
    let three = PathBuf::from("/c/app");
    let mut list = vec![entry("app", &one)];
    let second = plan_add(&list, &two).unwrap();
    assert_eq!(second.name, "app-2");
    list.push(entry(&second.name, &second.path));
    let third = plan_add(&list, &three).unwrap();
    assert_eq!(third.name, "app-3");
    assert_eq!(third.path, three);
}

#[test]
fn plan_add_leaves_existing_entries_unchanged() {
    let existing = vec![
        entry("app", Path::new("/a/app")),
        entry("x", Path::new("/x")),
    ];
    let before = existing.clone();
    let _ = plan_add(&existing, Path::new("/b/app"));
    let _ = plan_add(&existing, Path::new("/x"));
    assert_eq!(existing, before);
    let empty = plan_add(&[], Path::new("/b/app")).unwrap();
    assert_eq!(empty.name, "app");
}

#[test]
fn health_reports_each_state_without_canonicalizing() {
    let dir = TempDir::new().unwrap();
    let home = dir.path();
    git_repo(home, "x");
    fs::create_dir_all(home.join("plain")).unwrap();
    fs::write(home.join("file"), "x").unwrap();
    assert_eq!(health("~/x", home), RepositoryHealth::Ok);
    assert_eq!(health("~/x/../x", home), RepositoryHealth::Ok);
    assert_eq!(health("~/gone", home), RepositoryHealth::FolderNotFound);
    assert_eq!(health("~/plain", home), RepositoryHealth::NotGit);
    assert_eq!(health("~/file", home), RepositoryHealth::NotADirectory);
    assert_eq!(
        RepositoryHealth::FolderNotFound.to_string(),
        "Folder not found"
    );
    assert_eq!(RepositoryHealth::NotGit.to_string(), "Not a git repository");
    assert_eq!(RepositoryHealth::NotADirectory.to_string(), "Not a folder");
}

#[cfg(unix)]
#[test]
fn a_file_or_a_symlink_loop_on_the_way_is_unresolvable() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("file"), "x").unwrap();
    let error = normalize("file/child", dir.path(), dir.path()).unwrap_err();
    assert!(matches!(error, PathProblem::Unresolvable(_)), "{error:?}");
    assert!(error.to_string().starts_with("Cannot resolve: "));
    std::os::unix::fs::symlink(dir.path().join("b"), dir.path().join("a")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("a"), dir.path().join("b")).unwrap();
    let error = normalize("a", dir.path(), dir.path()).unwrap_err();
    assert!(matches!(error, PathProblem::Unresolvable(_)), "{error:?}");
    let health = health("~/file/child", dir.path());
    assert!(
        matches!(health, RepositoryHealth::Unreadable(_)),
        "{health:?}"
    );
}
