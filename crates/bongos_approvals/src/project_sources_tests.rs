use std::path::{Path, PathBuf};

use bongos_project_repo::MachineRecordSource;
use tempfile::TempDir;

use crate::project_sources::ApprovalRecords;
use crate::verify_view::{file_stem, last_verify_dir, last_verify_path};

const STAMP: &str = "20200101T000000Z";
const LATER_STAMP: &str = "20200102T000000Z";

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "x = 1\n").unwrap();
}

fn dump(data: &Path, stem: &str, stamp: &str) -> PathBuf {
    data.join("approvals")
        .join("dumps")
        .join(format!("{stem}-{stamp}.toml"))
}

fn counts(source: &ApprovalRecords, project: &str) -> Vec<usize> {
    source.count(project).iter().map(|(_, n)| *n).collect()
}

#[test]
fn approvals_last_verify_and_dumps_are_listed_and_deleted() {
    let data = TempDir::new().unwrap();
    let last = last_verify_path(data.path(), "/work/a");
    let first = dump(data.path(), &file_stem("/work/a"), STAMP);
    let second = dump(data.path(), &file_stem("/work/a"), LATER_STAMP);
    for path in [&last, &first, &second] {
        touch(path);
    }
    let source = ApprovalRecords::new(data.path().to_path_buf());
    assert_eq!(counts(&source, "/work/a"), vec![1, 2]);
    let mut paths = source.paths("/work/a");
    paths.sort();
    let mut expected = vec![last.clone(), first.clone(), second.clone()];
    expected.sort();
    assert_eq!(paths, expected);

    source.forget("/work/a").unwrap();
    assert!(!last.exists() && !first.exists() && !second.exists());
    assert_eq!(counts(&source, "/work/a"), vec![0, 0]);
    // Rerunning after everything is gone succeeds.
    source.forget("/work/a").unwrap();
}

#[test]
fn approvals_other_projects_files_are_untouched() {
    let data = TempDir::new().unwrap();
    // Stems that share a prefix with the project's stem, and a stamp that is not one.
    let stem = file_stem("a");
    let kept = [
        last_verify_path(data.path(), "a-b"),
        dump(data.path(), &file_stem("a-b"), STAMP),
        dump(data.path(), &file_stem("b"), STAMP),
        dump(data.path(), &stem, "not-a-stamp"),
        dump(data.path(), &format!("{stem}-extra"), STAMP),
    ];
    let mine = dump(data.path(), &stem, STAMP);
    for path in kept.iter().chain([&mine]) {
        touch(path);
    }
    let source = ApprovalRecords::new(data.path().to_path_buf());
    assert_eq!(counts(&source, "a"), vec![0, 1]);
    source.forget("a").unwrap();
    assert!(!mine.exists());
    for path in &kept {
        assert!(path.exists(), "{} was deleted", path.display());
    }
}

#[test]
fn approvals_stem_sanitizing_matches_the_verify_views() {
    let data = TempDir::new().unwrap();
    let id = "/home/me/my project:1";
    let stem = file_stem(id);
    assert!(stem.starts_with("_home_me_my_project_1-"), "{stem}");
    let source = ApprovalRecords::new(data.path().to_path_buf());
    touch(&last_verify_dir(data.path()).join(format!("{stem}.toml")));
    touch(&dump(data.path(), &stem, STAMP));
    assert_eq!(counts(&source, id), vec![1, 1]);
    assert_eq!(
        source.paths(id)[0],
        last_verify_path(data.path(), id),
        "the last verify path is the verify view's"
    );
}

#[test]
fn approvals_missing_folders_count_zero() {
    let data = TempDir::new().unwrap();
    let source = ApprovalRecords::new(data.path().join("nothing"));
    assert_eq!(counts(&source, "a"), vec![0, 0]);
    assert!(source.paths("a").is_empty());
    source.forget("a").unwrap();
}
