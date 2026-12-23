//! Group landings against real git: a bare repository in a unique temporary directory is the
//! remote `origin`, a clone of it is the checkout [`land`] runs in (the leaf branches are local
//! branches there), and a seed repository makes the commits and moves the remote's branches as
//! another engine would.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bongos_project_repo::Git;
use futures::FutureExt as _;
use tempfile::TempDir;

use super::*;

const GROUP: &str = "group/feature";
const LEAF: &str = "leaf/a";
const TASK: &str = "task-a";

/// Runs git in `dir` with no user or system configuration, and returns its trimmed output.
// Blocking is fine here: the fixtures are made before, or between, the steps of a test.
#[allow(clippy::disallowed_methods)]
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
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

#[allow(clippy::disallowed_methods)]
fn tip(dir: &Path, reference: &str) -> Option<String> {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["rev-parse", "--verify", "--quiet", reference])
        .output()
        .expect("git runs");
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[allow(clippy::disallowed_methods)]
fn is_ancestor(dir: &Path, ancestor: &str, of: &str) -> bool {
    Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["merge-base", "--is-ancestor", ancestor, of])
        .status()
        .expect("git runs")
        .success()
}

/// A new commit on `parent` in `seed` holding `file` with `content`; no branch moves.
fn commit_file(seed: &Path, parent: &str, file: &str, content: &str, message: &str) -> String {
    git(seed, &["checkout", "-q", "--detach", parent]);
    std::fs::write(seed.join(file), content).unwrap();
    git(seed, &["add", file]);
    git(seed, &["commit", "-q", "-m", message]);
    git(seed, &["rev-parse", "HEAD"])
}

/// A new commit on `parent` in `seed` with the parent's tree; no branch moves.
fn empty_commit(seed: &Path, parent: &str, message: &str) -> String {
    let tree = git(seed, &["rev-parse", &format!("{parent}^{{tree}}")]);
    git(seed, &["commit-tree", &tree, "-p", parent, "-m", message])
}

fn set_remote(seed: &Path, branch: &str, sha: &str) {
    git(
        seed,
        &[
            "push",
            "-q",
            "origin",
            &format!("+{sha}:refs/heads/{branch}"),
        ],
    );
}

fn now() -> Timestamp {
    "2030-01-02T03:04:05Z".parse().unwrap()
}

/// Counts its runs, and fails each with `failure` when set. Each run checks that the merged tree
/// holds the files `expect` names.
#[derive(Default)]
struct Checks {
    runs: AtomicUsize,
    failure: Option<String>,
    expect: Vec<&'static str>,
}

impl Checks {
    fn runs(&self) -> usize {
        self.runs.load(Ordering::SeqCst)
    }
}

impl LandingChecksRun for Checks {
    fn run<'a>(&'a self, tree: &'a Path) -> BoxFuture<'a, Result<(), String>> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let missing = self
            .expect
            .iter()
            .find(|file| !tree.join(file).exists())
            .map(|file| format!("{file} is not in the merged tree"));
        let outcome = match (missing, &self.failure) {
            (Some(missing), _) => Err(missing),
            (None, Some(failure)) => Err(failure.clone()),
            (None, None) => Ok(()),
        };
        async move { outcome }.boxed()
    }
}

/// Records every result written.
#[derive(Default)]
struct Writer(Mutex<Vec<(String, TaskResult)>>);

impl Writer {
    fn written(&self) -> Vec<(String, TaskResult)> {
        self.0.lock().unwrap().clone()
    }
}

impl LandingResultWriter for Writer {
    fn write<'a>(&'a self, task: &'a str, result: TaskResult) -> BoxFuture<'a, Result<(), String>> {
        self.0.lock().unwrap().push((task.to_string(), result));
        async { Ok(()) }.boxed()
    }
}

struct Fixture {
    _temp: TempDir,
    base: PathBuf,
    remote: PathBuf,
    seed: PathBuf,
    checkout: PathBuf,
    run: PathBuf,
    /// The group branch's first head: the remote's `main`, holding `base.txt`.
    first: String,
}

impl Fixture {
    /// A remote whose `main` and group branch hold one commit, and a clone of it.
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        let remote = base.join("remote.git");
        let seed = base.join("seed");
        let checkout = base.join("checkout");
        git(&base, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
        std::fs::create_dir_all(&seed).unwrap();
        git(&seed, &["init", "-q", "-b", "main"]);
        std::fs::write(seed.join("base.txt"), "base\n").unwrap();
        git(&seed, &["add", "base.txt"]);
        git(&seed, &["commit", "-q", "-m", "first"]);
        let url = format!("file://{}", remote.display());
        git(&seed, &["remote", "add", "origin", &url]);
        git(&seed, &["push", "-q", "origin", "main"]);
        let first = git(&seed, &["rev-parse", "main"]);
        set_remote(&seed, GROUP, &first);
        git(&base, &["clone", "-q", &url, "checkout"]);
        Self {
            _temp: temp,
            run: base.join("run"),
            base,
            remote,
            seed,
            checkout,
            first,
        }
    }

    fn repo(&self) -> GroupRepo {
        let git = Git::locate().expect("git is installed").isolated();
        GroupRepo::new(git, &self.checkout, "origin")
    }

    /// A commit on `parent` adding `file`, made the local branch `branch` of the checkout.
    fn leaf(&self, branch: &str, parent: &str, file: &str, content: &str) -> String {
        let commit = commit_file(
            &self.seed,
            parent,
            file,
            content,
            &format!("work on {file}"),
        );
        self.give_checkout(branch, &commit);
        commit
    }

    /// Makes `commit` (of the seed) the local branch `branch` of the checkout.
    fn give_checkout(&self, branch: &str, commit: &str) {
        let checkout = self.checkout.display().to_string();
        git(
            &self.seed,
            &[
                "push",
                "-q",
                &checkout,
                &format!("+{commit}:refs/heads/{branch}"),
            ],
        );
    }

    fn remote_tip(&self, branch: &str) -> Option<String> {
        tip(&self.remote, &format!("refs/heads/{branch}"))
    }

    fn local_tip(&self, branch: &str) -> Option<String> {
        tip(&self.checkout, &format!("refs/heads/{branch}"))
    }

    fn land(
        &self,
        repo: &GroupRepo,
        source: LandSource,
        retries: u32,
        checks: &Checks,
        writer: &dyn LandingResultWriter,
    ) -> LandOutcome {
        let outcome = smol::block_on(land(LandRequest {
            repo,
            source,
            group_branch: GROUP,
            retries,
            checks,
            writer,
            run_directory: &self.run,
            now: now(),
        }));
        self.assert_no_scratch();
        outcome
    }

    fn land_leaf(&self, retries: u32, checks: &Checks, writer: &Writer) -> LandOutcome {
        self.land(&self.repo(), leaf_source(), retries, checks, writer)
    }

    /// No scratch worktree is left: the run directory is empty and git knows one worktree.
    fn assert_no_scratch(&self) {
        if self.run.exists() {
            let left: Vec<_> = std::fs::read_dir(&self.run)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            assert!(left.is_empty(), "scratch left behind: {left:?}");
        }
        let listing = git(&self.checkout, &["worktree", "list", "--porcelain"]);
        let trees = listing
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .count();
        assert_eq!(trees, 1, "{listing}");
    }

    /// Makes every push the remote receives fail.
    #[cfg(unix)]
    fn refuse_pushes(&self) {
        use std::os::unix::fs::PermissionsExt as _;
        let hook = self.remote.join("hooks").join("pre-receive");
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn leaf_source() -> LandSource {
    LandSource::Leaf {
        task: TASK.to_string(),
        branch: LEAF.to_string(),
    }
}

fn parents(dir: &Path, commit: &str) -> Vec<String> {
    git(dir, &["rev-list", "--parents", "-n", "1", commit])
        .split_whitespace()
        .skip(1)
        .map(str::to_string)
        .collect()
}

#[test]
fn a_clean_landing_pushes_one_merge_and_writes_landed() {
    let fixture = Fixture::new();
    let leaf = fixture.leaf(LEAF, &fixture.first, "a.txt", "a\n");
    let checks = Checks {
        expect: vec!["a.txt", "base.txt"],
        ..Checks::default()
    };
    let writer = Writer::default();

    let outcome = fixture.land_leaf(0, &checks, &writer);

    let head = fixture.remote_tip(GROUP).unwrap();
    assert_eq!(
        outcome,
        LandOutcome::Landed {
            commit: head.clone(),
            recovered: false
        }
    );
    assert_eq!(
        parents(&fixture.remote, &head),
        [fixture.first.clone(), leaf.clone()]
    );
    let range = format!("{}..{head}", fixture.first);
    assert_eq!(
        git(&fixture.remote, &["rev-list", "--merges", &range]),
        head,
        "exactly one merge commit"
    );
    assert_eq!(checks.runs(), 1);
    let written = writer.written();
    assert_eq!(written.len(), 1);
    let (task, result) = &written[0];
    assert_eq!(task, TASK);
    assert_eq!(result.kind, ResultKind::Branch);
    assert_eq!(result.state, Some(ResultState::Merged));
    assert_eq!(result.url, None);
    assert_eq!(
        result.landed(),
        Some(Landed {
            into: GROUP.to_string(),
            commit: head,
            at: now(),
        })
    );
    assert_eq!(fixture.local_tip(LEAF), Some(leaf));
}

#[test]
fn a_run_branch_lands_with_no_checks_and_no_result() {
    let fixture = Fixture::new();
    let run_branch = fixture.leaf("run/branch", &fixture.first, "r.txt", "r\n");
    let checks = Checks::default();
    let writer = Writer::default();

    let outcome = fixture.land(
        &fixture.repo(),
        LandSource::RunBranch {
            branch: "run/branch".to_string(),
        },
        0,
        &checks,
        &writer,
    );

    let head = fixture.remote_tip(GROUP).unwrap();
    assert_eq!(
        outcome,
        LandOutcome::Landed {
            commit: head.clone(),
            recovered: false
        }
    );
    assert_eq!(
        parents(&fixture.remote, &head),
        [fixture.first.clone(), run_branch.clone()]
    );
    assert_eq!(checks.runs(), 0, "a run branch lands with no checks");
    assert!(writer.written().is_empty(), "a run branch writes no result");
    assert_eq!(fixture.local_tip("run/branch"), Some(run_branch));
}

#[test]
fn two_leaves_landing_at_once_both_land_and_the_loser_reruns_its_checks() {
    let fixture = Fixture::new();
    let leaf = fixture.leaf(LEAF, &fixture.first, "a.txt", "a\n");
    let other = commit_file(&fixture.seed, &fixture.first, "b.txt", "b\n", "work on b");
    let other_tree = git(&fixture.seed, &["rev-parse", &format!("{other}^{{tree}}")]);
    let other_landed = git(
        &fixture.seed,
        &[
            "commit-tree",
            &other_tree,
            "-p",
            &fixture.first,
            "-p",
            &other,
            "-m",
            "Land leaf/b",
        ],
    );
    let seed = fixture.seed.clone();
    let racer = other_landed.clone();
    let pushes = Arc::new(AtomicUsize::new(0));
    let counted = pushes.clone();
    // Leaf b lands after this landing fetched and merged, before it pushes; once.
    let repo = fixture.repo().before_push(move || {
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            set_remote(&seed, GROUP, &racer);
        }
    });
    let checks = Checks {
        expect: vec!["a.txt"],
        ..Checks::default()
    };
    let writer = Writer::default();

    let outcome = fixture.land(&repo, leaf_source(), 1, &checks, &writer);

    let head = fixture.remote_tip(GROUP).unwrap();
    assert_eq!(
        outcome,
        LandOutcome::Landed {
            commit: head.clone(),
            recovered: false
        }
    );
    assert_eq!(
        parents(&fixture.remote, &head),
        [other_landed, leaf.clone()]
    );
    assert!(is_ancestor(&fixture.remote, &other, &head));
    assert!(is_ancestor(&fixture.remote, &leaf, &head));
    assert_eq!(
        checks.runs(),
        2,
        "the loser reran its checks on the new head"
    );
    assert_eq!(pushes.load(Ordering::SeqCst), 2);
    assert_eq!(writer.written().len(), 1);
    assert_eq!(writer.written()[0].1.landed().unwrap().commit, head);
    assert_eq!(fixture.local_tip(LEAF), Some(leaf));
}

#[test]
fn with_one_retry_a_second_lost_race_halts() {
    let fixture = Fixture::new();
    let leaf = fixture.leaf(LEAF, &fixture.first, "a.txt", "a\n");
    let seed = fixture.seed.clone();
    let remote = fixture.remote.clone();
    // Another landing moves the group branch before every push of this one.
    let repo = fixture.repo().before_push(move || {
        let head = tip(&remote, &format!("refs/heads/{GROUP}")).unwrap();
        let moved = empty_commit(&seed, &head, "another landing");
        set_remote(&seed, GROUP, &moved);
    });
    let checks = Checks::default();
    let writer = Writer::default();

    let outcome = fixture.land(&repo, leaf_source(), 1, &checks, &writer);

    let LandOutcome::Halted(message) = &outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(message, &format!("landing into {GROUP} lost 2 races"));
    assert_eq!(checks.runs(), 2);
    assert!(writer.written().is_empty());
    let head = fixture.remote_tip(GROUP).unwrap();
    assert!(
        !is_ancestor(&fixture.remote, &leaf, &head),
        "nothing of it was pushed"
    );
    assert_eq!(fixture.local_tip(LEAF), Some(leaf));
}

#[test]
fn a_failing_check_never_pushes() {
    let fixture = Fixture::new();
    let leaf = fixture.leaf(LEAF, &fixture.first, "a.txt", "a\n");
    let checks = Checks {
        failure: Some("tests failed".to_string()),
        ..Checks::default()
    };
    let writer = Writer::default();

    let outcome = fixture.land_leaf(3, &checks, &writer);

    assert_eq!(
        outcome,
        LandOutcome::CheckFailed("tests failed".to_string())
    );
    assert_eq!(checks.runs(), 1);
    assert_eq!(fixture.remote_tip(GROUP), Some(fixture.first.clone()));
    assert!(writer.written().is_empty());
    assert_eq!(fixture.local_tip(LEAF), Some(leaf));
}

#[test]
fn a_conflict_pushes_nothing_and_names_the_files() {
    let fixture = Fixture::new();
    let moved = commit_file(
        &fixture.seed,
        &fixture.first,
        "base.txt",
        "group\n",
        "group work",
    );
    set_remote(&fixture.seed, GROUP, &moved);
    let leaf = fixture.leaf(LEAF, &fixture.first, "base.txt", "leaf\n");
    let checks = Checks::default();
    let writer = Writer::default();

    let outcome = fixture.land_leaf(1, &checks, &writer);

    assert_eq!(
        outcome,
        LandOutcome::Conflict {
            files: vec!["base.txt".to_string()]
        }
    );
    assert_eq!(checks.runs(), 0);
    assert_eq!(fixture.remote_tip(GROUP), Some(moved));
    assert!(writer.written().is_empty());
    assert_eq!(fixture.local_tip(LEAF), Some(leaf));
}

#[test]
fn an_unreachable_remote_lands_and_writes_nothing() {
    let fixture = Fixture::new();
    let leaf = fixture.leaf(LEAF, &fixture.first, "a.txt", "a\n");
    let missing = format!("file://{}", fixture.base.join("missing.git").display());
    git(
        &fixture.checkout,
        &["remote", "set-url", "origin", &missing],
    );
    let checks = Checks::default();
    let writer = Writer::default();

    let outcome = fixture.land_leaf(1, &checks, &writer);

    assert!(
        matches!(outcome, LandOutcome::RemoteUnreachable(_)),
        "{outcome:?}"
    );
    assert_eq!(checks.runs(), 0);
    assert!(writer.written().is_empty());
    assert_eq!(fixture.remote_tip(GROUP), Some(fixture.first.clone()));
    assert_eq!(fixture.local_tip(LEAF), Some(leaf));
}

#[test]
fn a_remote_gone_before_the_push_is_unreachable_and_writes_nothing() {
    let fixture = Fixture::new();
    let leaf = fixture.leaf(LEAF, &fixture.first, "a.txt", "a\n");
    let remote = fixture.remote.clone();
    let moved = fixture.base.join("moved.git");
    let moved_to = moved.clone();
    let repo = fixture
        .repo()
        .before_push(move || std::fs::rename(&remote, &moved_to).unwrap());
    let checks = Checks::default();
    let writer = Writer::default();

    let outcome = fixture.land(&repo, leaf_source(), 1, &checks, &writer);

    assert!(
        matches!(outcome, LandOutcome::RemoteUnreachable(_)),
        "{outcome:?}"
    );
    assert!(writer.written().is_empty());
    assert_eq!(
        tip(&moved, &format!("refs/heads/{GROUP}")),
        Some(fixture.first.clone())
    );
    assert_eq!(fixture.local_tip(LEAF), Some(leaf));
}

#[test]
fn a_leaf_with_no_commits_has_nothing_to_land() {
    let fixture = Fixture::new();
    // Cut at the group head, with no commits of its own.
    fixture.give_checkout(LEAF, &fixture.first);
    let checks = Checks::default();
    let writer = Writer::default();

    let outcome = fixture.land_leaf(1, &checks, &writer);

    assert!(
        matches!(&outcome, LandOutcome::NothingToLand(message) if message.starts_with("nothing to land")),
        "{outcome:?}"
    );
    assert_eq!(checks.runs(), 0);
    assert!(writer.written().is_empty());
    assert_eq!(fixture.remote_tip(GROUP), Some(fixture.first.clone()));
    assert_eq!(fixture.local_tip(LEAF), Some(fixture.first));
}

#[test]
fn a_leaf_cut_at_an_older_group_head_with_no_commits_has_nothing_to_land() {
    let fixture = Fixture::new();
    fixture.give_checkout(LEAF, &fixture.first);
    let later = empty_commit(&fixture.seed, &fixture.first, "later group work");
    set_remote(&fixture.seed, GROUP, &later);
    let checks = Checks::default();
    let writer = Writer::default();

    let outcome = fixture.land_leaf(1, &checks, &writer);

    assert!(
        matches!(outcome, LandOutcome::NothingToLand(_)),
        "{outcome:?}"
    );
    assert!(writer.written().is_empty());
    assert_eq!(fixture.remote_tip(GROUP), Some(later));
    assert_eq!(fixture.local_tip(LEAF), Some(fixture.first));
}

#[cfg(unix)]
#[test]
fn a_landing_pushed_but_unrecorded_only_writes_its_result() {
    let fixture = Fixture::new();
    let leaf = fixture.leaf(LEAF, &fixture.first, "a.txt", "a\n");
    // The earlier landing pushed, then its engine died before writing the result.
    let unrecorded = fixture.land_leaf(0, &Checks::default(), &Writer::default());
    assert!(
        matches!(unrecorded, LandOutcome::Landed { .. }),
        "{unrecorded:?}"
    );
    // The group branch moved on since; any push would fail now.
    let merged = fixture.remote_tip(GROUP).unwrap();
    git(&fixture.seed, &["fetch", "-q", "origin"]);
    let later = empty_commit(&fixture.seed, &merged, "later group work");
    set_remote(&fixture.seed, GROUP, &later);
    fixture.refuse_pushes();
    let checks = Checks::default();
    let writer = Writer::default();

    let outcome = fixture.land_leaf(0, &checks, &writer);

    assert_eq!(
        outcome,
        LandOutcome::Landed {
            commit: merged.clone(),
            recovered: true
        }
    );
    assert_eq!(fixture.remote_tip(GROUP), Some(later), "no new push");
    assert_eq!(checks.runs(), 0);
    let written = writer.written();
    assert_eq!(written.len(), 1);
    assert_eq!(
        written[0].1.landed(),
        Some(Landed {
            into: GROUP.to_string(),
            commit: merged,
            at: now(),
        })
    );
    assert_eq!(fixture.local_tip(LEAF), Some(leaf));
}

#[test]
fn a_missing_source_branch_lands_nothing() {
    let fixture = Fixture::new();
    let checks = Checks::default();
    let writer = Writer::default();

    let outcome = fixture.land_leaf(1, &checks, &writer);

    assert!(matches!(outcome, LandOutcome::Failed(_)), "{outcome:?}");
    assert!(writer.written().is_empty());
    assert_eq!(fixture.remote_tip(GROUP), Some(fixture.first));
}

/// Fails every write.
struct FailingWriter;

impl LandingResultWriter for FailingWriter {
    fn write<'a>(
        &'a self,
        _task: &'a str,
        _result: TaskResult,
    ) -> BoxFuture<'a, Result<(), String>> {
        async { Err("the store is closed".to_string()) }.boxed()
    }
}

#[test]
fn a_result_that_cannot_be_written_is_unrecorded_after_the_push() {
    let fixture = Fixture::new();
    let leaf = fixture.leaf(LEAF, &fixture.first, "a.txt", "a\n");

    let outcome = fixture.land(
        &fixture.repo(),
        leaf_source(),
        0,
        &Checks::default(),
        &FailingWriter,
    );

    let head = fixture.remote_tip(GROUP).unwrap();
    assert_eq!(
        outcome,
        LandOutcome::Unrecorded {
            commit: head.clone(),
            message: "the store is closed".to_string()
        }
    );
    assert_eq!(
        parents(&fixture.remote, &head),
        [fixture.first.clone(), leaf]
    );
}

#[test]
fn a_name_that_could_be_an_option_is_rejected() {
    let fixture = Fixture::new();
    fixture.leaf(LEAF, &fixture.first, "a.txt", "a\n");
    let checks = Checks::default();
    let writer = Writer::default();

    let bad_leaf = fixture.land(
        &fixture.repo(),
        LandSource::Leaf {
            task: TASK.to_string(),
            branch: "-leaf".to_string(),
        },
        0,
        &checks,
        &writer,
    );
    let repo = fixture.repo();
    let bad_group = smol::block_on(land(LandRequest {
        repo: &repo,
        source: leaf_source(),
        group_branch: "-group",
        retries: 0,
        checks: &checks,
        writer: &writer,
        run_directory: &fixture.run,
        now: now(),
    }));

    assert!(
        matches!(&bad_leaf, LandOutcome::Failed(message) if message.starts_with("not a source branch name")),
        "{bad_leaf:?}"
    );
    assert!(
        matches!(&bad_group, LandOutcome::Failed(message) if message.starts_with("not a group branch name")),
        "{bad_group:?}"
    );
    assert_eq!(checks.runs(), 0);
    assert!(writer.written().is_empty());
    assert_eq!(fixture.remote_tip(GROUP), Some(fixture.first));
}

#[test]
fn a_stacked_leaf_cut_inside_a_landed_leaf_has_nothing_to_land() {
    let fixture = Fixture::new();
    let first_commit = commit_file(&fixture.seed, &fixture.first, "a.txt", "a\n", "a one");
    let tip_commit = commit_file(&fixture.seed, &first_commit, "a2.txt", "a2\n", "a two");
    fixture.give_checkout("stack/a", &tip_commit);
    let landed = fixture.land(
        &fixture.repo(),
        LandSource::Leaf {
            task: "task-s".to_string(),
            branch: "stack/a".to_string(),
        },
        0,
        &Checks::default(),
        &Writer::default(),
    );
    assert!(matches!(landed, LandOutcome::Landed { .. }), "{landed:?}");
    let head = fixture.remote_tip(GROUP).unwrap();
    // Cut from the landed leaf's first commit, with no commits of its own.
    fixture.give_checkout(LEAF, &first_commit);
    let checks = Checks::default();
    let writer = Writer::default();

    let outcome = fixture.land_leaf(0, &checks, &writer);

    assert!(
        matches!(outcome, LandOutcome::NothingToLand(_)),
        "{outcome:?}"
    );
    assert!(writer.written().is_empty());
    assert_eq!(checks.runs(), 0);
    assert_eq!(fixture.remote_tip(GROUP), Some(head));
}

#[test]
fn a_leaf_cut_from_a_base_brought_in_by_a_merge_has_nothing_to_land() {
    let fixture = Fixture::new();
    let older = commit_file(&fixture.seed, &fixture.first, "m1.txt", "m1\n", "base one");
    let newer = commit_file(&fixture.seed, &older, "m2.txt", "m2\n", "base two");
    let tree = git(&fixture.seed, &["rev-parse", &format!("{newer}^{{tree}}")]);
    let updated = git(
        &fixture.seed,
        &[
            "commit-tree",
            &tree,
            "-p",
            &fixture.first,
            "-p",
            &newer,
            "-m",
            "merge main into the group",
        ],
    );
    set_remote(&fixture.seed, GROUP, &updated);
    // Cut from a commit that came in through the merge's second parent.
    fixture.give_checkout(LEAF, &older);
    let checks = Checks::default();
    let writer = Writer::default();

    let outcome = fixture.land_leaf(0, &checks, &writer);

    assert!(
        matches!(outcome, LandOutcome::NothingToLand(_)),
        "{outcome:?}"
    );
    assert!(writer.written().is_empty());
    assert_eq!(checks.runs(), 0);
    assert_eq!(fixture.remote_tip(GROUP), Some(updated));
}
