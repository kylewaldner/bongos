//! Fixtures for the tests that prove a git spawn ignores the git variables it inherits: a decoy
//! repository and a work repository, made in the parent test before the hostile child runs.

use std::path::{Path, PathBuf};

use tempfile::TempDir;

/// Runs git in `dir` with no user or system configuration, and returns its trimmed output.
pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
    bongos_test_support::git::Isolation::new().git_in(dir, args)
}

/// Makes a repository at `path` on `main` with one commit, and returns that commit.
pub(crate) fn repository(path: &Path) -> String {
    std::fs::create_dir_all(path).unwrap();
    git(path, &["init", "-q", "-b", "main"]);
    commit(path, "first")
}

/// Commits a new file named after `name` in `path` and returns the commit.
pub(crate) fn commit(path: &Path, name: &str) -> String {
    std::fs::write(path.join(format!("{name}.txt")), name).unwrap();
    git(path, &["add", "."]);
    git(path, &["commit", "-q", "-m", name]);
    git(path, &["rev-parse", "HEAD"])
}

/// A temporary directory holding the (not yet made) repositories `decoy` and `work`.
pub(crate) fn pair() -> (TempDir, PathBuf, PathBuf) {
    let temp = TempDir::new().unwrap();
    let base = std::fs::canonicalize(temp.path()).unwrap();
    let decoy = base.join("decoy");
    let work = base.join("work");
    (temp, decoy, work)
}

/// The work repository a hostile child acts on, from `GIT_TEST_DIRECTORY`.
pub(crate) fn work_directory() -> PathBuf {
    PathBuf::from(std::env::var_os(bongos_git::testing::WORK_VARIABLE).expect("the work directory"))
}

/// The decoy repository's directory, as the hostile `GIT_DIR` names it.
pub(crate) fn decoy_git_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("GIT_DIR").expect("the hostile GIT_DIR"))
}

/// Runs the child half of `test` over `decoy` and `work` and asserts it passed.
pub(crate) fn assert_child_passes(test: &str, decoy: &Path, work: &Path) {
    let output = bongos_git::testing::hostile_child(test, decoy, work);
    assert!(
        bongos_git::testing::passed(&output),
        "the child run failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
