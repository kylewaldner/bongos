//! A generated large definitions tree for the read-count and perf tests. Nothing here is random
//! and nothing reads the clock, so every run builds the same files.

use std::fs;
use std::path::{Path, PathBuf};

const GROUPS: usize = 50;
/// Leaf tasks per group of the 5,000-task tree.
pub(crate) const FULL: usize = 100;
/// Leaf tasks per group of the smaller tree the read-count tests use.
pub(crate) const SMALL: usize = 10;

/// The task files of a tree of `per_group` leaves in each group: the root, every group and every
/// leaf.
pub(crate) const fn task_files(per_group: usize) -> usize {
    1 + GROUPS + GROUPS * per_group
}

const PROJECT: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Large\"\n";

const LANE_TABLE: &str = "schema = 1\n\n[[kind]]\nname = \"build\"\ncount = 2\n\
                          rules = [\"implement\"]\n\n[kind.binding]\npools = [\"jobs\"]\n\n[rules.implement]\nworkflow = \"implement\"\n";

const IMPLEMENT: &str = "schema = 1\nname = \"implement\"\nstart = \"work\"\n\n[nodes.work]\n\
                         kind = \"agent\"\nprompt = \"work.md\"\nroutes = [{ to = \"done\" }]\n\n\
                         [ends.done]\nkind = \"success\"\n";

const POOLS: &str = "schema = 1\n\n[[pool]]\nname = \"jobs\"\nkind = \"rw\"\n";

/// The shipped check settings with pools on, so the lane binding's pool reference and the pool references
/// rule have real input.
pub(crate) fn settings() -> bongos_project_repo::CheckSettings {
    bongos_project_repo::CheckSettings::shipped().with("pools.enabled", true.into())
}

fn task(id: &str, extra: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{id}\"\nkind = \"other\"\n\
         created = 2026-01-01T10:00:00Z\n{extra}"
    )
}

fn write(root: &Path, relative: &str, text: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
    fs::write(path, text).expect("write");
}

/// A checkout in a new temporary folder whose `definitions/` holds a valid project with one
/// root task, 50 groups of `per_group` leaf tasks each, a lane table, a pools declaration and one
/// workflow; the lane kind binds the declared pool. Every leaf has a todo that names that workflow.
pub(crate) fn large_checkout(per_group: usize) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    write(&root, "definitions/project.toml", PROJECT);
    write(&root, "definitions/task.toml", &task("root", ""));
    write(&root, "definitions/lanes/lanes.toml", LANE_TABLE);
    write(&root, "definitions/pools/pools.toml", POOLS);
    write(
        &root,
        "definitions/workflows/implement/workflow.toml",
        IMPLEMENT,
    );
    write(
        &root,
        "definitions/workflows/implement/work.md",
        "Read the plan.\n",
    );
    for group in 0..GROUPS {
        write(
            &root,
            &format!("definitions/tasks/g{group}/task.toml"),
            &task(&format!("g{group}"), ""),
        );
        for leaf in 0..per_group {
            let id = format!("g{group}-t{leaf}");
            let todos = format!("[[todos]]\nname = \"build {id}\"\nworkflow = \"implement\"\n");
            write(
                &root,
                &format!("definitions/tasks/g{group}/tasks/t{leaf}/task.toml"),
                &task(&id, &todos),
            );
        }
    }
    (dir, root)
}
