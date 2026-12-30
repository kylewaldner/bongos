//! Proof that a git spawn ignores the git variables it inherits. [`hostile_child`] re-runs one test
//! of the current test binary in a child whose environment really holds `GIT_DIR`,
//! `GIT_WORK_TREE` and `GIT_INDEX_FILE` naming a decoy repository and a numbered configuration
//! entry (`core.bare=true`); the test's child half, told apart by [`in_hostile_child`], reads the
//! repository to act on from `GIT_TEST_DIRECTORY`, runs the site and asserts it read that one. The
//! parent's own environment is never written.

use std::path::Path;
use std::process::Output;

/// Set on the child, so the test knows which half it is.
const MARKER: &str = "BONGOS_GIT_HOSTILE_CHILD";

/// The variable naming the repository the child acts on.
pub const WORK_VARIABLE: &str = "GIT_TEST_DIRECTORY";

/// Re-runs `test` (its full path in the test binary, as `--exact` takes it) in a child of the
/// current test binary with the hostile git variables naming `decoy` and `GIT_TEST_DIRECTORY`
/// naming `work`, and returns the child's output. The caller makes both repositories first.
pub fn hostile_child(test: &str, decoy: &Path, work: &Path) -> Output {
    let binary = std::env::current_exe().expect("the test binary's path");
    let git_dir = decoy.join(".git");
    let mut command = util::command::new_command(binary);
    command
        .args(["--exact", test, "--nocapture"])
        .env(MARKER, "1")
        .env(WORK_VARIABLE, work)
        .env("GIT_DIR", &git_dir)
        .env("GIT_WORK_TREE", decoy)
        .env("GIT_INDEX_FILE", git_dir.join("index"))
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.bare")
        .env("GIT_CONFIG_VALUE_0", "true")
        .kill_on_drop(true);
    crate::run_blocking(command.output()).expect("running the test binary")
}

/// Whether this process is the child half of a [`hostile_child`] run.
pub fn in_hostile_child() -> bool {
    std::env::var_os(MARKER).is_some()
}

/// Whether the child half's run of `test` passed: it exited successfully and ran one test.
pub fn passed(output: &Output) -> bool {
    output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed")
}
