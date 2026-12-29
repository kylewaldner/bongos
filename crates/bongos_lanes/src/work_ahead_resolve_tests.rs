//! A person's choices for a worked-ahead leaf whose parent changed, each one transaction on the
//! record; the rebase against real git in a repository of its own temporary directory (`main` the
//! default branch, `parent` the parent's branch, `child` the child's), reading no user or system
//! configuration.

use std::path::{Path, PathBuf};
use std::process::Command;

use bongos_confine::safe_git::SafeGit;
use bongos_lanes_model::{ParentChange, TaskId, WorkAheadRecord, WorkAheadState};
use bongos_project_repo::StateWriter;
use tempfile::TempDir;

use crate::store::{put_work_ahead, read_work_ahead};
use crate::test_support::writer;
use crate::{RebaseArgs, continue_on, park, rebase_onto_default};

const NOW: &str = "2026-03-01T10:00:00Z";

fn child() -> TaskId {
    TaskId::new("C")
}

fn changed(why: ParentChange) -> WorkAheadRecord {
    WorkAheadRecord {
        child: child(),
        parent: TaskId::new("P"),
        edge: "after".to_string(),
        state: WorkAheadState::ParentChanged {
            why,
            since: "2026-03-01T09:00:00Z".to_string(),
        },
        lane: None,
        run_id: None,
        pending_merge: None,
        merged_tip: Some("abc".to_string()),
        changed: vec!["a.rs".to_string()],
        engine: None,
        accepted: None,
    }
}

fn put(writer: &StateWriter, record: &WorkAheadRecord) {
    writer.transact(|tx| put_work_ahead(tx, record)).unwrap();
}

fn stored(writer: &StateWriter) -> Option<WorkAheadRecord> {
    writer.read(read_work_ahead).unwrap().remove(&child())
}

fn history(writer: &StateWriter) -> Vec<String> {
    writer
        .read(|read| read.task("C"))
        .unwrap()
        .map(|record| {
            record
                .history
                .into_iter()
                .map(|entry| entry.event)
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn continue_after_a_halt_resumes_and_accepts_the_halt() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    put(&writer, &changed(ParentChange::Halted));

    let line = continue_on(&writer, &child(), None, &[], "Ada", NOW).unwrap();

    let after = stored(&writer).unwrap();
    assert!(after.state.is_active());
    assert_eq!(after.accepted, Some(ParentChange::Halted));
    assert_eq!(after.parent, TaskId::new("P"));
    assert_eq!(after.merged_tip.as_deref(), Some("abc"));
    assert_eq!(line, "Ada continued C ahead of P after it changed");
    assert_eq!(history(&writer), [line]);

    // Active now: a second choice is refused and writes nothing.
    assert!(continue_on(&writer, &child(), None, &[], "Ada", NOW).is_err());
    assert!(park(&writer, &child(), "Ada", NOW).is_err());
    assert_eq!(stored(&writer).unwrap(), after);
}

#[test]
fn continue_after_a_split_moves_the_record_to_a_picked_leaf() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    put(&writer, &changed(ParentChange::Split));
    let leaves = [TaskId::new("P1"), TaskId::new("P2")];

    let unpicked = continue_on(&writer, &child(), None, &leaves, "Ada", NOW).unwrap_err();
    assert!(unpicked.to_string().contains("P1, P2"), "{unpicked}");
    let stranger = continue_on(
        &writer,
        &child(),
        Some(&TaskId::new("X")),
        &leaves,
        "Ada",
        NOW,
    );
    assert!(stranger.is_err());
    let no_leaves = continue_on(&writer, &child(), None, &[], "Ada", NOW);
    assert!(no_leaves.is_err());
    assert_eq!(stored(&writer).unwrap(), changed(ParentChange::Split));

    continue_on(&writer, &child(), Some(&leaves[1]), &leaves, "Ada", NOW).unwrap();

    let after = stored(&writer).unwrap();
    assert!(after.state.is_active());
    assert_eq!(after.parent, TaskId::new("P2"));
    assert_eq!(
        after.merged_tip, None,
        "the new parent is merged from scratch"
    );
    assert_eq!(after.accepted, None);
}

#[test]
fn continue_after_a_rewrite_merges_the_new_tip_again() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    put(&writer, &changed(ParentChange::Rewritten));

    continue_on(&writer, &child(), None, &[], "Ada", NOW).unwrap();

    let after = stored(&writer).unwrap();
    assert!(after.state.is_active());
    // Cleared, so the rewritten tip is merged (and may conflict) instead of raised again.
    assert_eq!(after.merged_tip, None);
    assert_eq!(after.accepted, None);
}

#[test]
fn park_leaves_the_child_waiting_until_it_is_continued() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    put(&writer, &changed(ParentChange::Cancelled));

    let line = park(&writer, &child(), "Ada", NOW).unwrap();

    let after = stored(&writer).unwrap();
    assert_eq!(
        after.state,
        WorkAheadState::Parked {
            by: "Ada".to_string(),
            since: NOW.to_string(),
        }
    );
    assert_eq!(line, "Ada parked C after P changed");
    assert!(
        park(&writer, &child(), "Ada", NOW).is_err(),
        "already parked"
    );

    // Continued from parked, it accepts nothing: a change the parent still shows comes back.
    continue_on(&writer, &child(), None, &[], "Bo", NOW).unwrap();
    let resumed = stored(&writer).unwrap();
    assert!(resumed.state.is_active());
    assert_eq!(resumed.accepted, None);
}

/// A repository whose `main` holds `a.txt`; `child` is cut from `parent` after its commit of
/// `p.txt` and adds `c.txt`; `main` moves on with `m.txt`.
struct Repo {
    temp: TempDir,
    path: PathBuf,
    parent_tip: String,
}

impl Repo {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap().join("repo");
        std::fs::create_dir_all(&path).unwrap();
        let mut repo = Self {
            temp,
            path,
            parent_tip: String::new(),
        };
        repo.git(&["init", "--quiet", "-b", "main"]);
        repo.commit("main", "a.txt");
        repo.git(&["branch", "parent"]);
        repo.parent_tip = repo.commit("parent", "p.txt");
        repo.git(&["branch", "child", "parent"]);
        repo.commit("child", "c.txt");
        repo.commit("main", "m.txt");
        repo
    }

    fn envs(&self) -> [(&'static str, PathBuf); 4] {
        let home = self.temp.path().to_path_buf();
        [
            ("GIT_CONFIG_GLOBAL", PathBuf::from("/dev/null")),
            ("GIT_CONFIG_NOSYSTEM", PathBuf::from("1")),
            ("HOME", home.clone()),
            ("XDG_CONFIG_HOME", home.join(".config")),
        ]
    }

    fn safe_git(&self) -> SafeGit {
        let mut git = SafeGit::without_work_tree(self.path.join(".git"));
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

    #[allow(clippy::disallowed_methods)]
    fn git_in(&self, dir: &Path, args: &[&str]) -> String {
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

    fn git(&self, args: &[&str]) -> String {
        self.git_in(&self.path, args)
    }

    /// Commits `name` on `branch` (through a scratch worktree unless it is `main`); the commit.
    fn commit(&self, branch: &str, name: &str) -> String {
        let dir = if branch == "main" {
            self.path.clone()
        } else {
            let scratch = self.temp.path().join(format!("scratch-{branch}"));
            let path = scratch.to_str().unwrap();
            self.git(&["worktree", "add", "--quiet", path, branch]);
            scratch
        };
        std::fs::write(dir.join(name), format!("{name}\n")).unwrap();
        self.git_in(&dir, &["add", name]);
        self.git_in(&dir, &["commit", "--quiet", "-m", name]);
        let tip = self.git_in(&dir, &["rev-parse", "HEAD"]);
        if branch != "main" {
            self.git(&["worktree", "remove", "--force", dir.to_str().unwrap()]);
        }
        tip
    }

    fn tip(&self, branch: &str) -> String {
        self.git(&["rev-parse", branch])
    }

    fn kept(&self) -> Vec<String> {
        self.git(&["for-each-ref", "--format=%(refname)", "refs/bongos/kept/C/"])
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn args<'a>(&'a self, live_run: Option<&'a str>) -> RebaseArgs<'a> {
        RebaseArgs {
            repository: &self.path,
            child_branch: "child",
            default_branch: "main",
            live_run,
        }
    }

    fn record(&self) -> WorkAheadRecord {
        WorkAheadRecord {
            merged_tip: Some(self.parent_tip.clone()),
            ..changed(ParentChange::Cancelled)
        }
    }
}

#[test]
fn rebase_is_refused_while_a_run_on_the_child_is_live() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let repo = Repo::new();
    put(&writer, &repo.record());
    let before = repo.tip("child");

    let refused = rebase_onto_default(
        &writer,
        &repo.safe_git(),
        &child(),
        repo.args(Some("run-7")),
        "Ada",
        NOW,
    )
    .unwrap_err();

    assert!(
        refused.to_string().contains("run run-7 on C is live"),
        "{refused}"
    );
    assert_eq!(repo.tip("child"), before);
    assert!(repo.kept().is_empty());
    assert_eq!(stored(&writer).unwrap(), repo.record());
}

#[test]
fn rebase_keeps_the_old_tip_moves_the_child_onto_main_and_clears_the_record() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let repo = Repo::new();
    put(&writer, &repo.record());
    let old = repo.tip("child");

    let line = rebase_onto_default(
        &writer,
        &repo.safe_git(),
        &child(),
        repo.args(None),
        "Ada",
        NOW,
    )
    .unwrap();

    assert_eq!(repo.kept(), ["refs/bongos/kept/C/1"]);
    assert_eq!(repo.tip("refs/bongos/kept/C/1"), old);
    let new = repo.tip("child");
    assert_eq!(repo.git(&["rev-parse", "child^"]), repo.tip("main"));
    let files = repo.git(&["ls-tree", "--name-only", &new]);
    assert_eq!(
        files.lines().collect::<Vec<_>>(),
        ["a.txt", "c.txt", "m.txt"]
    );
    assert_eq!(stored(&writer), None, "the record is cleared");
    assert!(line.contains("kept at refs/bongos/kept/C/1"), "{line}");
    assert_eq!(history(&writer), [line]);
}

#[test]
fn a_rebase_conflict_lists_the_files_and_moves_nothing() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let repo = Repo::new();
    // `main` adds its own c.txt, which the child's c.txt conflicts with.
    std::fs::write(repo.path.join("c.txt"), "main's\n").unwrap();
    repo.git(&["add", "c.txt"]);
    repo.git(&["commit", "--quiet", "-m", "main c"]);
    put(&writer, &repo.record());
    let old = repo.tip("child");

    let refused = rebase_onto_default(
        &writer,
        &repo.safe_git(),
        &child(),
        repo.args(None),
        "Ada",
        NOW,
    )
    .unwrap_err();

    assert!(
        refused.to_string().contains("conflicts on c.txt"),
        "{refused}"
    );
    assert_eq!(repo.tip("child"), old);
    assert_eq!(repo.kept(), ["refs/bongos/kept/C/1"]);
    assert_eq!(stored(&writer).unwrap(), repo.record());
}

#[test]
fn a_rebase_of_an_active_record_is_refused() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let repo = Repo::new();
    let active = WorkAheadRecord {
        state: WorkAheadState::Active,
        ..repo.record()
    };
    put(&writer, &active);

    let refused = rebase_onto_default(
        &writer,
        &repo.safe_git(),
        &child(),
        repo.args(None),
        "Ada",
        NOW,
    );

    assert!(refused.is_err());
    assert!(repo.kept().is_empty());
    assert_eq!(stored(&writer).unwrap(), active);
}

// A rebase whose record write was lost leaves the branch moved and the record waiting: a rebase
// asked again moves nothing (the branch no longer holds the parent commit) and clears the record.
#[test]
fn a_rebase_asked_again_after_the_branch_moved_only_clears_the_record() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let repo = Repo::new();
    put(&writer, &repo.record());
    rebase_onto_default(
        &writer,
        &repo.safe_git(),
        &child(),
        repo.args(None),
        "Ada",
        NOW,
    )
    .unwrap();
    let moved = repo.tip("child");
    // The record write is lost: the record still waits.
    put(&writer, &repo.record());

    let line = rebase_onto_default(
        &writer,
        &repo.safe_git(),
        &child(),
        repo.args(None),
        "Bo",
        NOW,
    )
    .unwrap();

    assert_eq!(repo.tip("child"), moved, "the branch did not move again");
    assert_eq!(repo.kept(), ["refs/bongos/kept/C/1"], "nothing new is kept");
    assert_eq!(stored(&writer), None, "the record is cleared");
    assert!(line.contains("already moved"), "{line}");
}
