//! Forward merges against real git: each test makes its own repository in a unique temporary
//! directory, whose `main` is the base, `parent` the parent's branch and `child` the child's.
//! Git reads no user or system configuration and a home inside the temporary directory.

use std::path::{Path, PathBuf};
use std::process::Command;

use bongos_confine::safe_git::SafeGit;
use tempfile::TempDir;

use super::*;

struct Fixture {
    temp: TempDir,
    repo: PathBuf,
}

impl Fixture {
    /// A repository whose `main` holds `a.txt`; `parent` and `child` start at `main`'s commit.
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("temporary directory");
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let fixture = Self { temp, repo };
        fixture.git(&fixture.repo, &["init", "--quiet", "-b", "main"]);
        fixture.commit_file(&fixture.repo, "a.txt", "a\n", "base");
        fixture.git(&fixture.repo, &["branch", "parent"]);
        fixture.git(&fixture.repo, &["branch", "child"]);
        fixture
    }

    fn envs(&self) -> [(&'static str, PathBuf); 6] {
        let home = self.temp.path().to_path_buf();
        [
            ("GIT_CONFIG_GLOBAL", PathBuf::from("/dev/null")),
            ("GIT_CONFIG_NOSYSTEM", PathBuf::from("1")),
            ("HOME", home.clone()),
            ("XDG_CONFIG_HOME", home.join(".config")),
            ("GIT_AUTHOR_DATE", PathBuf::from("2000-01-01T00:00:00Z")),
            ("GIT_COMMITTER_DATE", PathBuf::from("2000-01-01T00:00:00Z")),
        ]
    }

    /// The git the code under test runs: isolated like [`Fixture::git`], with an identity.
    fn safe_git(&self) -> SafeGit {
        let mut git = SafeGit::without_work_tree(self.repo.join(".git"));
        for (key, value) in self.envs() {
            git = git.env(key, value);
        }
        for (key, value) in [
            ("GIT_AUTHOR_NAME", "Test"),
            ("GIT_AUTHOR_EMAIL", "test@example.com"),
            ("GIT_COMMITTER_NAME", "Test"),
            ("GIT_COMMITTER_EMAIL", "test@example.com"),
        ] {
            git = git.env(key, value);
        }
        git
    }

    /// Runs git in `dir` and returns its trimmed output; it must succeed.
    // Blocking is fine here: the fixtures are made before, or between, the steps of a test.
    #[allow(clippy::disallowed_methods)]
    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(dir)
            .envs(self.envs())
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// Commits `name` with `contents` on whatever `dir` has checked out.
    fn commit_file(&self, dir: &Path, name: &str, contents: &str, message: &str) -> String {
        std::fs::write(dir.join(name), contents).unwrap();
        self.git(dir, &["add", name]);
        self.git(dir, &["commit", "--quiet", "-m", message]);
        self.git(dir, &["rev-parse", "HEAD"])
    }

    /// Commits `name` with `contents` on `branch` without checking it out (the main checkout stays
    /// on `main`).
    fn commit_on(&self, branch: &str, name: &str, contents: &str) -> String {
        let scratch = self.temp.path().join(format!("scratch-{branch}"));
        self.git(
            &self.repo,
            &[
                "worktree",
                "add",
                "--quiet",
                scratch.to_str().unwrap(),
                branch,
            ],
        );
        let tip = self.commit_file(&scratch, name, contents, &format!("{branch}: {name}"));
        self.git(
            &self.repo,
            &["worktree", "remove", "--force", scratch.to_str().unwrap()],
        );
        tip
    }

    /// A worktree with `branch` checked out, at `name` under the temporary directory.
    fn worktree(&self, name: &str, branch: &str) -> PathBuf {
        let tree = self.temp.path().join(name);
        self.git(
            &self.repo,
            &["worktree", "add", "--quiet", tree.to_str().unwrap(), branch],
        );
        tree
    }

    fn tip(&self, branch: &str) -> String {
        self.git(&self.repo, &["rev-parse", &format!("refs/heads/{branch}")])
    }

    fn parents(&self, commit: &str) -> Vec<String> {
        self.git(&self.repo, &["rev-list", "--parents", "-n", "1", commit])
            .split_whitespace()
            .skip(1)
            .map(str::to_string)
            .collect()
    }

    /// How many commit objects the repository holds, reachable or not.
    fn commit_objects(&self) -> usize {
        self.git(
            &self.repo,
            &[
                "cat-file",
                "--batch-all-objects",
                "--batch-check=%(objecttype)",
            ],
        )
        .lines()
        .filter(|kind| *kind == "commit")
        .count()
    }
}

fn request<'a>(fixture: &'a Fixture, parent_tip: &'a str) -> ForwardRequest<'a> {
    ForwardRequest {
        repository: &fixture.repo,
        child_branch: "child",
        parent_branch: "parent",
        parent_tip,
    }
}

#[test]
fn clean_merge_moves_the_child_by_compare_and_swap() {
    let fixture = Fixture::new();
    let child = fixture.commit_on("child", "c.txt", "c\n");
    let tip = fixture.commit_on("parent", "p.txt", "p\n");
    let git = fixture.safe_git();
    assert!(need_blocking(&git, &request(&fixture, &tip)).unwrap());

    let merge = merge_idle_blocking(&git, &request(&fixture, &tip)).unwrap();

    assert_eq!(
        merge,
        ForwardMerge {
            outcome: ForwardOutcome::Merged {
                commits: 1,
                files: vec!["p.txt".to_string()],
            },
            base_sha: Some(tip.clone()),
        }
    );
    let new = fixture.tip("child");
    assert_eq!(fixture.parents(&new), vec![child, tip.clone()]);
    assert_eq!(
        fixture.git(&fixture.repo, &["log", "-1", "--format=%s", &new]),
        "merge parent into child (work ahead)"
    );
    assert_eq!(fixture.tip("parent"), tip);
    assert!(!need_blocking(&git, &request(&fixture, &tip)).unwrap());
}

#[test]
fn a_conflict_writes_nothing_and_names_the_paths() {
    let fixture = Fixture::new();
    let child = fixture.commit_on("child", "a.txt", "child\n");
    let tip = fixture.commit_on("parent", "a.txt", "parent\n");
    let commits = fixture.commit_objects();

    let merge = merge_idle_blocking(&fixture.safe_git(), &request(&fixture, &tip)).unwrap();

    assert_eq!(
        merge,
        ForwardMerge {
            outcome: ForwardOutcome::Conflicted {
                paths: vec!["a.txt".to_string()],
            },
            base_sha: None,
        }
    );
    assert_eq!(fixture.tip("child"), child);
    assert_eq!(fixture.commit_objects(), commits);
}

#[test]
fn a_clean_checkout_is_merged_in_its_tree() {
    let fixture = Fixture::new();
    let child = fixture.commit_on("child", "c.txt", "c\n");
    let tip = fixture.commit_on("parent", "p.txt", "p\n");
    let tree = fixture.worktree("child-tree", "child");

    let merge = merge_idle_blocking(&fixture.safe_git(), &request(&fixture, &tip)).unwrap();

    assert_eq!(
        merge.outcome,
        ForwardOutcome::Merged {
            commits: 1,
            files: vec!["p.txt".to_string()],
        }
    );
    let new = fixture.tip("child");
    assert_eq!(fixture.git(&tree, &["rev-parse", "HEAD"]), new);
    assert_eq!(fixture.parents(&new), vec![child, tip]);
    assert_eq!(std::fs::read_to_string(tree.join("p.txt")).unwrap(), "p\n");
    assert_eq!(fixture.git(&tree, &["status", "--porcelain"]), "");
}

#[test]
fn a_dirty_checkout_is_deferred_with_nothing_written() {
    let fixture = Fixture::new();
    let child = fixture.commit_on("child", "c.txt", "c\n");
    let tip = fixture.commit_on("parent", "p.txt", "p\n");
    let tree = fixture.worktree("child-tree", "child");
    std::fs::write(tree.join("c.txt"), "edited\n").unwrap();
    let commits = fixture.commit_objects();

    let merge = merge_idle_blocking(&fixture.safe_git(), &request(&fixture, &tip)).unwrap();

    assert_eq!(
        merge,
        ForwardMerge {
            outcome: ForwardOutcome::Deferred,
            base_sha: None,
        }
    );
    assert_eq!(fixture.tip("child"), child);
    assert_eq!(fixture.commit_objects(), commits);
    assert_eq!(
        std::fs::read_to_string(tree.join("c.txt")).unwrap(),
        "edited\n"
    );
}

#[test]
fn a_moved_child_fails_the_swap_and_is_merged_again_from_its_new_tip() {
    let fixture = Fixture::new();
    let child = fixture.commit_on("child", "c.txt", "c\n");
    let tip = fixture.commit_on("parent", "p.txt", "p\n");
    let mut attempts = Vec::new();
    let mut moved = None;

    let merge = smol::block_on(merge_idle_with(
        &fixture.safe_git(),
        &request(&fixture, &tip),
        &mut |attempt| {
            attempts.push(attempt);
            if attempt == 1 {
                // Another writer moves the child between the merge and the swap.
                moved = Some(fixture.commit_on("child", "d.txt", "d\n"));
            }
        },
    ))
    .unwrap();

    let moved = moved.expect("the child was moved");
    assert_ne!(moved, child);
    assert_eq!(attempts, vec![1, 2]);
    assert_eq!(
        merge.outcome,
        ForwardOutcome::Merged {
            commits: 1,
            files: vec!["p.txt".to_string()],
        }
    );
    let new = fixture.tip("child");
    assert_eq!(fixture.parents(&new), vec![moved, tip]);
}

#[test]
fn a_leftover_index_lock_delays_the_merge_in_the_tree() {
    let fixture = Fixture::new();
    let child = fixture.commit_on("child", "c.txt", "c\n");
    let tip = fixture.commit_on("parent", "p.txt", "p\n");
    let tree = fixture.worktree("child-tree", "child");
    let git_dir = PathBuf::from(fixture.git(&tree, &["rev-parse", "--absolute-git-dir"]));
    let lock = git_dir.join("index.lock");
    std::fs::write(&lock, "").unwrap();

    let merge =
        merge_in_tree_blocking(&fixture.safe_git(), &request(&fixture, &tip), &tree).unwrap();

    let ForwardOutcome::Delayed { files } = &merge.outcome else {
        panic!("expected Delayed, got {merge:?}");
    };
    assert_eq!(files.len(), 1);
    assert!(files[0].ends_with("index.lock"), "{files:?}");
    assert_eq!(merge.base_sha, None);
    assert_eq!(fixture.tip("child"), child);
    assert!(lock.exists());
}

#[test]
fn a_dirty_file_the_merge_changes_delays_it_and_others_do_not() {
    let fixture = Fixture::new();
    let child = fixture.commit_on("child", "c.txt", "c\n");
    let tip = fixture.commit_on("parent", "p.txt", "p\n");
    let tree = fixture.worktree("child-tree", "child");
    let git = fixture.safe_git();
    std::fs::write(tree.join("p.txt"), "mine\n").unwrap();

    let merge = merge_in_tree_blocking(&git, &request(&fixture, &tip), &tree).unwrap();

    assert_eq!(
        merge.outcome,
        ForwardOutcome::Delayed {
            files: vec!["p.txt".to_string()],
        }
    );
    assert_eq!(fixture.tip("child"), child);

    std::fs::remove_file(tree.join("p.txt")).unwrap();
    std::fs::write(tree.join("notes.txt"), "notes\n").unwrap();
    let merge = merge_in_tree_blocking(&git, &request(&fixture, &tip), &tree).unwrap();

    assert!(
        matches!(merge.outcome, ForwardOutcome::Merged { commits: 1, .. }),
        "{merge:?}"
    );
    assert_eq!(fixture.parents(&fixture.tip("child")), vec![child, tip]);
    assert_eq!(
        std::fs::read_to_string(tree.join("notes.txt")).unwrap(),
        "notes\n"
    );
}

#[test]
fn a_conflict_in_the_tree_stays_there() {
    let fixture = Fixture::new();
    let child = fixture.commit_on("child", "a.txt", "child\n");
    let tip = fixture.commit_on("parent", "a.txt", "parent\n");
    let tree = fixture.worktree("child-tree", "child");

    let merge =
        merge_in_tree_blocking(&fixture.safe_git(), &request(&fixture, &tip), &tree).unwrap();

    assert_eq!(
        merge.outcome,
        ForwardOutcome::Conflicted {
            paths: vec!["a.txt".to_string()],
        }
    );
    assert_eq!(fixture.tip("child"), child);
    assert_eq!(
        fixture.git(&tree, &["rev-parse", "MERGE_HEAD"]),
        tip,
        "the merge is left in progress"
    );
}

#[test]
fn a_parent_tip_already_in_the_child_is_up_to_date() {
    let fixture = Fixture::new();
    let tip = fixture.tip("main");
    let child = fixture.commit_on("child", "c.txt", "c\n");
    let git = fixture.safe_git();
    let commits = fixture.commit_objects();

    assert!(!need_blocking(&git, &request(&fixture, &tip)).unwrap());
    let merge = merge_idle_blocking(&git, &request(&fixture, &tip)).unwrap();

    assert_eq!(
        merge,
        ForwardMerge {
            outcome: ForwardOutcome::UpToDate,
            base_sha: Some(tip),
        }
    );
    assert_eq!(fixture.tip("child"), child);
    assert_eq!(fixture.commit_objects(), commits);
}

#[test]
fn the_diff_against_the_merged_tip_lists_only_the_childs_files() {
    let fixture = Fixture::new();
    fixture.commit_on("child", "c.txt", "c\n");
    let tip = fixture.commit_on("parent", "p.txt", "p\n");
    let git = fixture.safe_git();
    let merge = merge_idle_blocking(&git, &request(&fixture, &tip)).unwrap();
    let merged_tip = merge.base_sha.unwrap();
    fixture.commit_on("child", "d.txt", "d\n");

    let own = own_files_blocking(&git, &fixture.repo, "child", &merged_tip).unwrap();

    assert_eq!(own, vec!["c.txt".to_string(), "d.txt".to_string()]);
    let all = fixture.git(
        &fixture.repo,
        &["diff", "--name-only", "main", "refs/heads/child"],
    );
    assert!(
        all.contains("p.txt"),
        "the plain diff shows the parent's file: {all}"
    );
}

#[test]
fn a_child_without_the_merged_tip_has_no_own_diff() {
    let fixture = Fixture::new();
    let tip = fixture.commit_on("parent", "p.txt", "p\n");
    let git = fixture.safe_git();
    assert!(own_files_blocking(&git, &fixture.repo, "child", &tip).is_err());
}

/// `child` cut from `parent` after the parent's commit of `p.txt`, then the child's own commit of
/// `c.txt`, and `main` moved on with `m.txt`: the parent's tip the child holds, and the child's.
fn child_on_parent(fixture: &Fixture) -> (String, String) {
    let parent = fixture.commit_on("parent", "p.txt", "p\n");
    fixture.git(&fixture.repo, &["branch", "-f", "child", "parent"]);
    let child = fixture.commit_on("child", "c.txt", "c\n");
    fixture.commit_file(&fixture.repo, "m.txt", "m\n", "main moves on");
    (parent, child)
}

fn rebase_request<'a>(fixture: &'a Fixture, merged_tip: &'a str) -> RebaseRequest<'a> {
    RebaseRequest {
        repository: &fixture.repo,
        child: "C",
        child_branch: "child",
        merged_tip,
        default_branch: "main",
    }
}

fn files_of(fixture: &Fixture, commit: &str) -> Vec<String> {
    fixture
        .git(&fixture.repo, &["ls-tree", "--name-only", commit])
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn a_rewritten_parent_tip_does_not_descend_from_the_merged_tip() {
    let fixture = Fixture::new();
    let merged = fixture.commit_on("parent", "p.txt", "p\n");
    let git = fixture.safe_git();
    let newer = fixture.commit_on("parent", "q.txt", "q\n");
    assert!(descends_blocking(&git, &fixture.repo, &merged, &newer).unwrap());
    fixture.git(&fixture.repo, &["branch", "-f", "parent", "main"]);
    let rewritten = fixture.commit_on("parent", "r.txt", "r\n");
    assert!(!descends_blocking(&git, &fixture.repo, &merged, &rewritten).unwrap());
}

#[test]
fn rebase_keeps_the_old_tip_then_moves_the_child_onto_the_default_branch() {
    let fixture = Fixture::new();
    let (parent, child) = child_on_parent(&fixture);
    let git = fixture.safe_git();

    let outcome = rebase_onto_default_blocking(&git, &rebase_request(&fixture, &parent)).unwrap();

    let new = fixture.tip("child");
    assert_eq!(
        outcome,
        RebaseOutcome::Rebased {
            kept: "refs/bongos/kept/C/1".to_string(),
            old: child.clone(),
            new: new.clone(),
        }
    );
    assert_eq!(fixture.parents(&new), vec![fixture.tip("main")]);
    assert_eq!(files_of(&fixture, &new), ["a.txt", "c.txt", "m.txt"]);
    assert_eq!(
        fixture.git(&fixture.repo, &["rev-parse", "refs/bongos/kept/C/1"]),
        child
    );
    assert_eq!(
        default_branch_blocking(&git, &fixture.repo).unwrap(),
        "main"
    );

    // A second rebase keeps under the next free number.
    let second = rebase_onto_default_blocking(&git, &rebase_request(&fixture, &new)).unwrap();
    let RebaseOutcome::Rebased { kept, .. } = second else {
        panic!("{second:?}");
    };
    assert_eq!(kept, "refs/bongos/kept/C/2");
}

#[test]
fn a_rebase_conflict_keeps_the_old_tip_and_leaves_the_branch() {
    let fixture = Fixture::new();
    let parent = fixture.commit_on("parent", "p.txt", "p\n");
    fixture.git(&fixture.repo, &["branch", "-f", "child", "parent"]);
    let child = fixture.commit_on("child", "a.txt", "child\n");
    fixture.commit_file(&fixture.repo, "a.txt", "main\n", "main edits a");
    let git = fixture.safe_git();

    let outcome = rebase_onto_default_blocking(&git, &rebase_request(&fixture, &parent)).unwrap();

    assert_eq!(
        outcome,
        RebaseOutcome::Conflicted {
            kept: "refs/bongos/kept/C/1".to_string(),
            paths: vec!["a.txt".to_string()],
        }
    );
    assert_eq!(fixture.tip("child"), child);
    assert_eq!(
        fixture.git(&fixture.repo, &["rev-parse", "refs/bongos/kept/C/1"]),
        child
    );
}

#[test]
fn a_failed_rebase_swap_keeps_the_old_ref() {
    let fixture = Fixture::new();
    let (parent, _) = child_on_parent(&fixture);
    let git = fixture.safe_git();
    let mut moved = None;
    let request = rebase_request(&fixture, &parent);

    let result = futures::executor::block_on(rebase_onto_default_with(&git, &request, &mut || {
        moved = Some(fixture.commit_on("child", "late.txt", "late\n"));
    }));

    assert!(result.is_err(), "{result:?}");
    assert_eq!(Some(fixture.tip("child")), moved);
    assert!(
        !fixture
            .git(&fixture.repo, &["for-each-ref", "refs/bongos/kept/C/"])
            .is_empty()
    );
}

#[test]
fn a_clean_checkout_of_the_child_is_rebased_in_its_tree() {
    let fixture = Fixture::new();
    let (parent, _) = child_on_parent(&fixture);
    let tree = fixture.worktree("child-tree", "child");
    let git = fixture.safe_git();

    let outcome = rebase_onto_default_blocking(&git, &rebase_request(&fixture, &parent)).unwrap();

    let RebaseOutcome::Rebased { new, .. } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(fixture.git(&tree, &["rev-parse", "HEAD"]), new);
    assert!(tree.join("m.txt").exists());
    assert!(!tree.join("p.txt").exists());
    assert_eq!(fixture.git(&tree, &["status", "--porcelain"]), "");

    // A dirty checkout refuses, writing nothing.
    std::fs::write(tree.join("c.txt"), "edited\n").unwrap();
    let before = fixture.tip("child");
    assert!(rebase_onto_default_blocking(&git, &rebase_request(&fixture, &new)).is_err());
    assert_eq!(fixture.tip("child"), before);
    assert_eq!(
        fixture
            .git(&fixture.repo, &["for-each-ref", "refs/bongos/kept/C/"])
            .lines()
            .count(),
        1
    );
}
