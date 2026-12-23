//! Tests of the `group-finish-guard` built-in: a bare git remote in a unique temporary directory
//! whose group branch holds what landed, a clone of it as the group's trusted checkout, and the
//! group's steps read from an in-memory tree as the fresh read gives them. Leaves land directly (a
//! merge commit on the group branch, recorded as `landed`) or by their own pull request into the
//! group branch (the pull request watch records `landed` at its merge commit).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use bongos_project_repo::Git;
use bongos_work::pr_watch::{Verdict, record};
use bongos_work_model::fixtures::{ctx, file_mut, find, group, id_of, leaf, pr_ship, tree, update};
use bongos_work_model::store::{Task, WorkTree};
use bongos_work_model::{
    Extra, GroupBranch, Landed, ResultKind, ResultState, Status, TaskFile, TaskResult,
};
use bongos_workflow_model::definition::parse;
use bongos_workflow_model::{Failure, FailureReason, NodeKey, RunState};
use serde_json::Value;
use tempfile::TempDir;

use crate::builtin_group_guard::{
    GroupGuardNode, GroupSteps, GuardStep, NO_LANDED_STEPS, group_steps, refusal,
};
use crate::builtin_nodes::{BuiltinNode, BuiltinStart};
use crate::runtime::{RunBinding, RunSetup, TaskSource};
use crate::worktrees::{RunWorktree, TaskCheckout};

const RUN: &str = "01890a5d-ac96-774b-bcce-b30200000013";
const GROUP: &str = "group/feature";

/// Runs git in `dir` with no user or system configuration and returns its trimmed output; panics
/// when it fails.
// Blocking is fine here: the fixtures are made before the steps of a test.
#[allow(clippy::disallowed_methods)]
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(["-c", "commit.gpgsign=false"])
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

struct World {
    _temp: TempDir,
    base: PathBuf,
    seed: PathBuf,
    checkout: PathBuf,
}

impl World {
    /// A remote whose `main` and group branch hold one commit, a seed clone that writes to it,
    /// and a clone of it as the group's checkout.
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        let remote = base.join("remote.git");
        let seed = base.join("seed");
        git(&base, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
        std::fs::create_dir_all(&seed).unwrap();
        git(&seed, &["init", "-q", "-b", "main"]);
        std::fs::write(seed.join("base.txt"), "base\n").unwrap();
        git(&seed, &["add", "base.txt"]);
        git(&seed, &["commit", "-q", "-m", "first"]);
        let url = format!("file://{}", remote.display());
        git(&seed, &["remote", "add", "origin", &url]);
        git(&seed, &["push", "-q", "origin", "main"]);
        git(
            &seed,
            &["push", "-q", "origin", &format!("main:refs/heads/{GROUP}")],
        );
        git(&base, &["clone", "-q", &url, "checkout"]);
        Self {
            _temp: temp,
            checkout: base.join("checkout"),
            base,
            seed,
        }
    }

    /// Commits `file` on a side branch `name` cut from `from` and pushes it; its head.
    fn side_commit(&self, name: &str, from: &str, file: &str) -> String {
        git(&self.seed, &["fetch", "-q", "origin"]);
        git(
            &self.seed,
            &["checkout", "-q", "-B", name, &format!("origin/{from}")],
        );
        std::fs::write(self.seed.join(file), format!("{file}\n")).unwrap();
        git(&self.seed, &["add", file]);
        git(&self.seed, &["commit", "-q", "-m", file]);
        git(&self.seed, &["push", "-q", "-f", "origin", name]);
        git(&self.seed, &["rev-parse", "HEAD"])
    }

    /// Lands `file` on the group branch by a merge commit, as a landing or a merged pull request
    /// into the group branch makes one; the merge commit.
    fn land(&self, file: &str) -> String {
        let side = format!("step-{file}");
        self.side_commit(&side, GROUP, file);
        git(
            &self.seed,
            &["checkout", "-q", "-B", "group", &format!("origin/{GROUP}")],
        );
        git(
            &self.seed,
            &[
                "merge",
                "-q",
                "--no-ff",
                "-m",
                &format!("land {file}"),
                &side,
            ],
        );
        git(
            &self.seed,
            &["push", "-q", "origin", &format!("group:{GROUP}")],
        );
        git(&self.seed, &["rev-parse", "HEAD"])
    }

    fn binding(&self) -> RunBinding {
        let file = group_file();
        let run_dir = self.base.join("runs");
        std::fs::create_dir_all(&run_dir).unwrap();
        RunBinding {
            workflow: "ship group".to_string(),
            task_id: "group".to_string(),
            task_dir: self.base.join("task"),
            run_dir: run_dir.clone(),
            attempt_dir: run_dir.clone(),
            worktree: RunWorktree {
                run_dir: run_dir.clone(),
                path: run_dir.join("tree"),
                branch: "group-run-1".to_string(),
                git_dir: run_dir.join("tree").join(".git"),
            },
            checkout: TaskCheckout {
                slug: "group".to_string(),
                worktree: Some(self.checkout.clone()),
                branch: Some(GROUP.to_string()),
            },
            inputs: Vec::new(),
            setup: RunSetup {
                task_source: Some(TaskSource {
                    task_toml: self.base.join("task").join("task.toml"),
                    file,
                    parent_goal: None,
                }),
                ..Default::default()
            },
        }
    }

    /// One try of the guard with the steps `steps` gives, and what it ended in.
    fn guard(&self, steps: GroupSteps) -> Result<Value, Failure> {
        let node = GroupGuardNode::new(Git::locate().expect("git is installed").isolated(), steps);
        let definition = parse(
            r#"
schema = 1
name = "t"
start = "guard"

[nodes.guard]
kind = "program"
use = "group-finish-guard"
output = { result = { type = "choice", values = ["passed"] }, head = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#,
        )
        .unwrap();
        let state = RunState::default();
        let key = NodeKey::new("guard", 1);
        let binding = self.binding();
        node.start(BuiltinStart {
            run: RUN,
            definition: &definition,
            state: &state,
            key: &key,
            try_number: 1,
            binding: Some(&binding),
            facts: crate::runtime::RunFacts::default(),
            permit: Default::default(),
            mode: Default::default(),
            unattended_approvals: false,
        })?;
        node.wait_finished(1).remove(0).outcome
    }
}

fn group_file() -> TaskFile {
    let mut file = TaskFile::new("group", bongos_work_model::Kind::Other);
    file.group_branch = Some(Box::new(GroupBranch {
        name: GROUP.to_string(),
        repository: None,
        landing: None,
        landing_retries: None,
        update_when_behind: None,
        design_workflow: None,
        finish_workflow: None,
        extra: Extra::new(),
    }));
    file
}

fn steps_of(tree: WorkTree) -> GroupSteps {
    Arc::new(move |_: &RunBinding| {
        let id = id_of(&tree, "group");
        group_steps(&tree, &id)
    })
}

fn failing_read() -> GroupSteps {
    Arc::new(|_: &RunBinding| Err("the remote did not answer".to_string()))
}

fn pr_url(number: u32) -> String {
    format!("https://github.com/acme/widgets/pull/{number}")
}

/// A leaf of the group that landed directly at `commit`.
fn landed_leaf(slug: &str, commit: &str) -> Task {
    let mut task = pr_ship(slug);
    let mut result = TaskResult {
        kind: ResultKind::Branch,
        url: None,
        state: Some(ResultState::Merged),
        urls: Vec::new(),
        extra: Extra::new(),
    };
    result.set_landed(Some(Landed {
        into: GROUP.to_string(),
        commit: commit.to_string(),
        at: ctx().at,
    }));
    file_mut(&mut task).result = Some(result);
    task
}

/// A leaf of the group with its own pull request into the group branch, open.
fn pr_leaf(slug: &str, number: u32) -> Task {
    let mut task = pr_ship(slug);
    file_mut(&mut task).result = Some(TaskResult {
        kind: ResultKind::Pr,
        url: Some(pr_url(number)),
        state: Some(ResultState::Open),
        urls: Vec::new(),
        extra: Extra::new(),
    });
    task
}

/// The tree whose branch-owning group `group` holds `children`.
fn group_tree(children: Vec<Task>) -> WorkTree {
    let mut task = group("group", children);
    *file_mut(&mut task) = group_file();
    tree(vec![task])
}

/// `tree` with the pull request watch's write of a merged verdict for `slug`.
fn merged(mut tree: WorkTree, slug: &str, number: u32, commit: Option<&str>) -> WorkTree {
    let verdict = Verdict {
        task: id_of(&tree, slug),
        url: pr_url(number),
        state: ResultState::Merged,
        merge_commit: commit.map(str::to_string),
    };
    let change = record(verdict)(&tree, &ctx()).expect("the watch's write is accepted");
    update(&mut tree, &change);
    tree
}

fn failed(outcome: Result<Value, Failure>) -> Failure {
    match outcome {
        Ok(value) => panic!("the guard passed: {value}"),
        Err(failure) => failure,
    }
}

#[test]
fn direct_mode_passes_with_every_step_landed_or_cancelled() {
    let world = World::new();
    let a = world.land("a.txt");
    let b = world.land("b.txt");
    let tree = group_tree(vec![
        landed_leaf("a", &a),
        landed_leaf("b", &b),
        leaf("c", Status::Cancelled),
    ]);
    let passed = world.guard(steps_of(tree)).expect("the guard passes");
    assert_eq!(passed["result"], "passed");
    assert_eq!(passed["head"], b);
}

#[test]
fn direct_mode_fails_naming_a_step_landed_outside_the_group_branch() {
    let world = World::new();
    let a = world.land("a.txt");
    // `b` names a commit the group branch never had.
    let elsewhere = world.side_commit("elsewhere", "main", "b.txt");
    let tree = group_tree(vec![landed_leaf("a", &a), landed_leaf("b", &elsewhere)]);
    let failure = failed(world.guard(steps_of(tree)));
    assert_eq!(failure.reason, FailureReason::UnfinishedWork);
    assert_eq!(failure.detail, format!("b is not in {GROUP}"));
}

#[test]
fn a_step_that_never_landed_fails_the_guard_by_name() {
    let world = World::new();
    let a = world.land("a.txt");
    let tree = group_tree(vec![landed_leaf("a", &a), pr_ship("open")]);
    let failure = failed(world.guard(steps_of(tree)));
    assert_eq!(failure.detail, format!("open is not in {GROUP}"));
}

#[test]
fn pull_request_mode_passes_with_the_merge_commits_the_watch_recorded() {
    let world = World::new();
    let a = world.land("a.txt");
    let b = world.land("b.txt");
    let tree = group_tree(vec![
        pr_leaf("a", 1),
        pr_leaf("b", 2),
        leaf("c", Status::Cancelled),
    ]);
    let tree = merged(tree, "a", 1, Some(&a));
    let tree = merged(tree, "b", 2, Some(&b));
    let steps = group_steps(&tree, &id_of(&tree, "group")).unwrap();
    assert_eq!(steps[0].landed.as_deref(), Some(a.as_str()));
    let passed = world.guard(steps_of(tree)).expect("the guard passes");
    assert_eq!(passed["head"], b);
}

#[test]
fn pull_request_mode_fails_naming_a_merge_with_no_recorded_commit() {
    let world = World::new();
    let a = world.land("a.txt");
    world.land("b.txt");
    let tree = group_tree(vec![pr_leaf("a", 1), pr_leaf("b", 2)]);
    let tree = merged(tree, "a", 1, Some(&a));
    // The provider named no merge commit: the watch writes no landed, so `b` cannot be checked.
    let tree = merged(tree, "b", 2, None);
    let failure = failed(world.guard(steps_of(tree)));
    assert_eq!(failure.detail, format!("b is not in {GROUP}"));
}

#[test]
fn a_group_whose_steps_are_all_cancelled_ships_nothing() {
    let world = World::new();
    let tree = group_tree(vec![
        leaf("a", Status::Cancelled),
        leaf("b", Status::Cancelled),
    ]);
    let failure = failed(world.guard(steps_of(tree)));
    assert_eq!(failure.detail, NO_LANDED_STEPS);
    let empty = group_tree(Vec::new());
    assert_eq!(failed(world.guard(steps_of(empty))).detail, NO_LANDED_STEPS);
}

#[test]
fn a_fresh_read_that_fails_fails_the_guard() {
    let world = World::new();
    world.land("a.txt");
    let failure = failed(world.guard(failing_read()));
    assert_eq!(failure.reason, FailureReason::ServiceUnavailable);
    assert!(
        failure.detail.contains("cannot be read fresh")
            && failure.detail.contains("did not answer"),
        "{}",
        failure.detail
    );
}

#[test]
fn a_group_branch_the_remote_lacks_fails_the_guard() {
    let world = World::new();
    git(
        &world.seed,
        &["push", "-q", "origin", &format!(":refs/heads/{GROUP}")],
    );
    let tree = group_tree(vec![leaf("a", Status::Cancelled)]);
    let failure = failed(world.guard(steps_of(tree)));
    assert_ne!(failure.reason, FailureReason::UnfinishedWork, "{failure:?}");
}

#[test]
fn the_refusal_reads_only_what_landed_and_never_passes_a_text_that_is_no_commit() {
    let step = |name: &str, cancelled: bool, landed: Option<&str>| GuardStep {
        name: name.to_string(),
        cancelled,
        landed: landed.map(str::to_string),
    };
    let all = |_: &str| true;
    assert_eq!(refusal(&[], GROUP, all), Some(NO_LANDED_STEPS.to_string()));
    assert_eq!(
        refusal(
            &[step("a", false, Some("x")), step("b", true, None)],
            GROUP,
            all
        ),
        None
    );
    assert_eq!(
        refusal(&[step("a", false, None)], GROUP, all),
        Some(format!("a is not in {GROUP}"))
    );
    // A recorded commit that is no object id never reaches git, and is not in the branch.
    let world = World::new();
    world.land("a.txt");
    let tree = group_tree(vec![landed_leaf("a", "--output=/x")]);
    assert_eq!(find(&tree, "a").slug, "a");
    let failure = failed(world.guard(steps_of(tree)));
    assert_eq!(failure.detail, format!("a is not in {GROUP}"));
}
