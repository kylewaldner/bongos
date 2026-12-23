//! Group branch updates against real git: a bare repository in a unique temporary directory is the
//! remote `origin`, a clone of it is the checkout [`update`] runs in, and a seed repository makes
//! the commits and moves the remote's branches as another engine would.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bongos_project_repo::Git;
use bongos_workflow_model::FailureClass;
use tempfile::TempDir;

use super::*;
use crate::group_landing::LandOutcome;

const GROUP: &str = "group/feature";
const MAIN: &str = "main";
const LEAF: &str = "leaf/a";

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

fn parents(dir: &Path, commit: &str) -> Vec<String> {
    git(dir, &["rev-list", "--parents", "-n", "1", commit])
        .split_whitespace()
        .skip(1)
        .map(str::to_string)
        .collect()
}

struct Fixture {
    _temp: TempDir,
    base: PathBuf,
    remote: PathBuf,
    seed: PathBuf,
    checkout: PathBuf,
    run: PathBuf,
    /// The first commit: the remote's `main` and group branch, holding `base.txt`.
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
        git(&base, &["init", "-q", "--bare", "-b", MAIN, "remote.git"]);
        std::fs::create_dir_all(&seed).unwrap();
        git(&seed, &["init", "-q", "-b", MAIN]);
        std::fs::write(seed.join("base.txt"), "base\n").unwrap();
        git(&seed, &["add", "base.txt"]);
        git(&seed, &["commit", "-q", "-m", "first"]);
        let url = format!("file://{}", remote.display());
        git(&seed, &["remote", "add", "origin", &url]);
        git(&seed, &["push", "-q", "origin", MAIN]);
        let first = git(&seed, &["rev-parse", MAIN]);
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

    fn remote_tip(&self, branch: &str) -> Option<String> {
        tip(&self.remote, &format!("refs/heads/{branch}"))
    }

    /// Moves the remote's `main` on by a commit adding `file`; the new head.
    fn advance_main(&self, file: &str, content: &str) -> String {
        let main = self.remote_tip(MAIN).unwrap();
        git(&self.seed, &["fetch", "-q", "origin"]);
        let moved = commit_file(&self.seed, &main, file, content, &format!("main {file}"));
        set_remote(&self.seed, MAIN, &moved);
        moved
    }

    /// Lands a leaf adding `file` on the group branch as a merge commit, as a landing would, and
    /// keeps the leaf's branch on the remote and in the checkout; the new group head.
    fn land_leaf(&self, file: &str, content: &str) -> String {
        let head = self.remote_tip(GROUP).unwrap();
        git(&self.seed, &["fetch", "-q", "origin"]);
        let leaf = commit_file(&self.seed, &head, file, content, &format!("work on {file}"));
        set_remote(&self.seed, LEAF, &leaf);
        let checkout = self.checkout.display().to_string();
        git(
            &self.seed,
            &[
                "push",
                "-q",
                &checkout,
                &format!("+{leaf}:refs/heads/{LEAF}"),
            ],
        );
        let tree = git(&self.seed, &["rev-parse", &format!("{leaf}^{{tree}}")]);
        let landed = git(
            &self.seed,
            &[
                "commit-tree",
                &tree,
                "-p",
                &head,
                "-p",
                &leaf,
                "-m",
                "Land leaf/a",
            ],
        );
        set_remote(&self.seed, GROUP, &landed);
        landed
    }

    fn update_with(&self, repo: &GroupRepo, retries: u32) -> UpdateOutcome {
        let outcome = smol::block_on(update(UpdateRequest {
            repo,
            group_branch: GROUP,
            default_branch: MAIN,
            retries,
            run_directory: &self.run,
        }));
        self.assert_no_scratch();
        outcome
    }

    fn update(&self, retries: u32) -> UpdateOutcome {
        self.update_with(&self.repo(), retries)
    }

    /// Every branch of the remote and the checkout but the group branch, as `<ref> <object id>`.
    fn other_refs(&self) -> Vec<String> {
        let group = format!("refs/heads/{GROUP}");
        [&self.remote, &self.checkout]
            .iter()
            .flat_map(|dir| {
                git(dir, &["for-each-ref", "--format=%(refname) %(objectname)"])
                    .lines()
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .filter(|line| {
                let name = line.split_whitespace().next().unwrap_or_default();
                // The remote-tracking refs move with every fetch; the rest never may.
                name != group && !name.starts_with("refs/remotes/")
            })
            .collect()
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

#[test]
fn a_just_created_group_branch_is_up_to_date_and_untouched() {
    let fixture = Fixture::new();

    let outcome = fixture.update(1);

    assert_eq!(outcome, UpdateOutcome::UpToDate);
    assert_eq!(outcome.failure_reason(), None);
    assert_eq!(fixture.remote_tip(GROUP), Some(fixture.first.clone()));
}

#[test]
fn a_branch_ahead_of_main_is_up_to_date_and_untouched() {
    let fixture = Fixture::new();
    let landed = fixture.land_leaf("a.txt", "a\n");

    let outcome = fixture.update(1);

    assert_eq!(outcome, UpdateOutcome::UpToDate);
    assert_eq!(fixture.remote_tip(GROUP), Some(landed));
}

#[test]
fn a_behind_branch_gains_exactly_one_merge_commit() {
    let fixture = Fixture::new();
    let landed = fixture.land_leaf("a.txt", "a\n");
    let main = fixture.advance_main("m.txt", "m\n");

    let outcome = fixture.update(0);

    let head = fixture.remote_tip(GROUP).unwrap();
    assert_eq!(outcome, UpdateOutcome::Merged { oid: head.clone() });
    assert_eq!(
        parents(&fixture.remote, &head),
        [landed.clone(), main.clone()]
    );
    let range = format!("{landed}..{head}");
    assert_eq!(
        git(&fixture.remote, &["rev-list", "--merges", &range]),
        head,
        "exactly one merge commit"
    );
    assert_eq!(
        git(&fixture.remote, &["rev-list", "--count", &range]),
        "2",
        "the merge and main's one new commit"
    );
    assert_eq!(fixture.remote_tip(MAIN), Some(main));
    let files = git(&fixture.remote, &["ls-tree", "--name-only", &head]);
    assert_eq!(
        files.lines().collect::<Vec<_>>(),
        ["a.txt", "base.txt", "m.txt"]
    );
}

#[test]
fn an_update_never_moves_a_leaf_branch_or_main() {
    let fixture = Fixture::new();
    fixture.land_leaf("a.txt", "a\n");
    fixture.advance_main("m.txt", "m\n");
    let before = fixture.other_refs();
    assert!(
        before
            .iter()
            .any(|line| line.starts_with(&format!("refs/heads/{LEAF} "))),
        "{before:?}"
    );

    let outcome = fixture.update(0);

    assert!(
        matches!(outcome, UpdateOutcome::Merged { .. }),
        "{outcome:?}"
    );
    assert_eq!(fixture.other_refs(), before);
}

#[test]
fn a_conflict_pushes_nothing_and_names_the_files() {
    let fixture = Fixture::new();
    let group = commit_file(
        &fixture.seed,
        &fixture.first,
        "base.txt",
        "group\n",
        "group work",
    );
    set_remote(&fixture.seed, GROUP, &group);
    fixture.advance_main("base.txt", "main\n");

    let outcome = fixture.update(1);

    assert_eq!(
        outcome,
        UpdateOutcome::Conflict {
            files: vec!["base.txt".to_string()]
        }
    );
    assert_eq!(
        outcome.recorded(),
        bongos_work_model::groups::UpdateOutcome::Conflicted
    );
    assert_eq!(fixture.remote_tip(GROUP), Some(group));
}

#[test]
fn an_update_racing_a_landing_retries_once_and_merges() {
    let fixture = Fixture::new();
    let main = fixture.advance_main("m.txt", "m\n");
    let racer = commit_file(&fixture.seed, &fixture.first, "b.txt", "b\n", "landed b");
    let seed = fixture.seed.clone();
    let moved = racer.clone();
    let pushes = Arc::new(AtomicUsize::new(0));
    let counted = pushes.clone();
    // A landing moves the group branch after this update fetched and merged, before it pushes;
    // once.
    let repo = fixture.repo().before_push(move || {
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            set_remote(&seed, GROUP, &moved);
        }
    });

    let outcome = fixture.update_with(&repo, 1);

    let head = fixture.remote_tip(GROUP).unwrap();
    assert_eq!(outcome, UpdateOutcome::Merged { oid: head.clone() });
    assert_eq!(pushes.load(Ordering::SeqCst), 2, "exactly one retry");
    assert_eq!(parents(&fixture.remote, &head), [racer, main]);
}

#[test]
fn past_the_retry_bound_an_update_halts_naming_the_group_branch() {
    let fixture = Fixture::new();
    fixture.advance_main("m.txt", "m\n");
    let seed = fixture.seed.clone();
    let remote = fixture.remote.clone();
    // A landing moves the group branch before every push of this update.
    let repo = fixture.repo().before_push(move || {
        let head = tip(&remote, &format!("refs/heads/{GROUP}")).unwrap();
        let moved = empty_commit(&seed, &head, "another landing");
        set_remote(&seed, GROUP, &moved);
    });

    let outcome = fixture.update_with(&repo, 1);

    assert_eq!(
        outcome,
        UpdateOutcome::Halted(format!("updating {GROUP} lost 2 races"))
    );
    assert_eq!(
        outcome.failure_reason(),
        LandOutcome::Halted(String::new()).failure_reason(),
        "the same reason as a landing that lost its races"
    );
    let head = fixture.remote_tip(GROUP).unwrap();
    let main = fixture.remote_tip(MAIN).unwrap();
    assert!(
        !git(&fixture.remote, &["rev-list", &head]).contains(&main),
        "nothing of it was pushed"
    );
}

#[test]
fn an_unreachable_remote_pushes_nothing_and_is_an_environment_failure() {
    let fixture = Fixture::new();
    fixture.advance_main("m.txt", "m\n");
    let missing = format!("file://{}", fixture.base.join("missing.git").display());
    git(
        &fixture.checkout,
        &["remote", "set-url", "origin", &missing],
    );

    let outcome = fixture.update(1);

    assert!(
        matches!(outcome, UpdateOutcome::RemoteUnreachable(_)),
        "{outcome:?}"
    );
    let reason = outcome.failure_reason().unwrap();
    assert_eq!(reason, FailureReason::RemoteUnreachable);
    assert_eq!(reason.class(), FailureClass::Environment);
    assert_eq!(fixture.remote_tip(GROUP), Some(fixture.first.clone()));
}

#[cfg(unix)]
#[test]
fn an_update_pushed_but_unrecorded_reruns_as_up_to_date() {
    let fixture = Fixture::new();
    fixture.advance_main("m.txt", "m\n");
    // The earlier update pushed, then its engine died before recording it.
    let pushed = fixture.update(0);
    let UpdateOutcome::Merged { oid } = pushed else {
        panic!("{pushed:?}");
    };
    fixture.refuse_pushes();

    let outcome = fixture.update(0);

    assert_eq!(outcome, UpdateOutcome::UpToDate);
    assert_eq!(fixture.remote_tip(GROUP), Some(oid), "no new push");
}

#[test]
fn a_name_that_could_be_an_option_is_rejected() {
    let fixture = Fixture::new();
    let repo = fixture.repo();

    let outcome = smol::block_on(update(UpdateRequest {
        repo: &repo,
        group_branch: "-group",
        default_branch: MAIN,
        retries: 0,
        run_directory: &fixture.run,
    }));

    assert!(
        matches!(&outcome, UpdateOutcome::Failed(message) if message.starts_with("not a group branch name")),
        "{outcome:?}"
    );
    assert_eq!(fixture.remote_tip(GROUP), Some(fixture.first));
}
