//! Tests of the `group-give-back` built-in: a bare git remote in a unique temporary directory, a
//! clone of it as the group's checkout, and a group run's tree cut in that clone from the group
//! branch, as a group run makes it.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bongos_project_repo::{Git, Location, StateApplyHooks, StateStore};
use bongos_work::group_landing::LandOutcome;
use bongos_work::group_store::GroupStore;
use bongos_work_model::{GroupBranch, Kind, Status, TaskFile, Timestamp};
use bongos_workflow_model::definition::parse;
use bongos_workflow_model::{Failure, FailureClass, FailureReason, NodeKey, RunState};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::builtin_group_give_back::{GroupGiveBackNode, finish_value};
use crate::builtin_group_update::GroupUpdateNode;
use crate::builtin_nodes::{BuiltinNode, BuiltinStart};
use crate::runtime::{RunBinding, RunSetup, TaskSource};
use crate::worktrees::{RunWorktree, TaskCheckout};

const RUN: &str = "01890a5d-ac96-774b-bcce-b30200000003";
const GROUP_ID: &str = "01890a5d-0000-7000-8000-00000000000a";
const GROUP: &str = "group/feature";
const RUN_BRANCH: &str = "group-feature-run-1";

/// Runs git in `dir` with no user or system configuration; its output and whether it succeeded.
// Blocking is fine here: the fixtures are made before, or between, the steps of a test.
#[allow(clippy::disallowed_methods)]
fn git_status(dir: &Path, args: &[&str]) -> (bool, String) {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("git runs");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.success(), text.trim().to_string())
}

/// Runs git in `dir` and returns its trimmed output; panics when it fails.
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
    remote: PathBuf,
    seed: PathBuf,
    checkout: PathBuf,
    tree: PathBuf,
    first: String,
}

impl World {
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
        git(
            &seed,
            &[
                "push",
                "-q",
                "origin",
                &format!("{first}:refs/heads/{GROUP}"),
            ],
        );
        git(&base, &["clone", "-q", &url, "checkout"]);
        Self {
            _temp: temp,
            tree: base.join("runs").join("run"),
            base,
            remote,
            seed,
            checkout,
            first,
        }
    }

    /// Cuts the group run's tree from the group branch as the remote has it now, as a group run
    /// starts.
    fn cut_run_tree(&self) {
        let tracking = format!("refs/remotes/origin/{GROUP}");
        git(
            &self.checkout,
            &[
                "fetch",
                "-q",
                "origin",
                &format!("+refs/heads/{GROUP}:{tracking}"),
            ],
        );
        let shown = self.tree.to_str().unwrap().to_string();
        git(
            &self.checkout,
            &["worktree", "add", "-q", "-b", RUN_BRANCH, &shown, &tracking],
        );
    }

    /// Commits `content` as `file` on the run's branch in its tree; the new head.
    fn commit_in_tree(&self, file: &str, content: &str) -> String {
        std::fs::write(self.tree.join(file), content).unwrap();
        git(&self.tree, &["add", file]);
        git(&self.tree, &["commit", "-q", "-m", &format!("run {file}")]);
        git(&self.tree, &["rev-parse", "HEAD"])
    }

    fn remote_tip(&self, branch: &str) -> String {
        git(
            &self.remote,
            &["rev-parse", &format!("refs/heads/{branch}")],
        )
    }

    fn is_ancestor(&self, ancestor: &str, of: &str) -> bool {
        git_status(&self.remote, &["merge-base", "--is-ancestor", ancestor, of]).0
    }

    /// Moves the remote's `branch` on from `parent` by a commit writing `file`; the new head.
    fn advance(&self, branch: &str, parent: &str, file: &str, content: &str) -> String {
        git(&self.seed, &["fetch", "-q", "origin"]);
        git(&self.seed, &["checkout", "-q", "--detach", parent]);
        std::fs::write(self.seed.join(file), content).unwrap();
        git(&self.seed, &["add", file]);
        git(
            &self.seed,
            &["commit", "-q", "-m", &format!("{branch} {file}")],
        );
        let head = git(&self.seed, &["rev-parse", "HEAD"]);
        git(
            &self.seed,
            &[
                "push",
                "-q",
                "-f",
                "origin",
                &format!("{head}:refs/heads/{branch}"),
            ],
        );
        head
    }

    fn node(&self) -> GroupGiveBackNode {
        GroupGiveBackNode::new(Git::locate().expect("git is installed").isolated())
            .with_default_retries(1)
    }

    fn task_dir(&self) -> PathBuf {
        self.base.join("task")
    }

    /// The group's `task.toml`, written in its folder, and the binding of its group run.
    fn binding(&self) -> RunBinding {
        let file = group_task();
        std::fs::create_dir_all(self.task_dir()).unwrap();
        std::fs::write(
            self.task_dir().join("task.toml"),
            toml::to_string(&file).unwrap(),
        )
        .unwrap();
        let run_dir = self.base.join("runs");
        RunBinding {
            workflow: "update group branch".to_string(),
            task_id: GROUP_ID.to_string(),
            task_dir: self.task_dir(),
            run_dir: run_dir.clone(),
            attempt_dir: run_dir.clone(),
            worktree: RunWorktree {
                run_dir,
                path: self.tree.clone(),
                branch: RUN_BRANCH.to_string(),
                git_dir: self.tree.join(".git"),
            },
            checkout: TaskCheckout {
                slug: "group".to_string(),
                worktree: Some(self.checkout.clone()),
                branch: Some(GROUP.to_string()),
            },
            inputs: Vec::new(),
            setup: RunSetup {
                task_source: Some(TaskSource {
                    task_toml: self.task_dir().join("task.toml"),
                    file,
                    parent_goal: None,
                }),
                ..Default::default()
            },
        }
    }

    /// One try of `node` (a program node of `use_name`) over `binding`, and what it ended in.
    fn try_node(
        node: &dyn BuiltinNode,
        wait: impl FnOnce() -> Result<Value, Failure>,
        use_name: &str,
        binding: &RunBinding,
    ) -> Result<Value, Failure> {
        let definition = parse(&format!(
            r#"
schema = 1
name = "t"
start = "step"

[nodes.step]
kind = "program"
use = "{use_name}"
output = {{ result = {{ type = "text" }} }}
routes = [{{ to = "done" }}]

[ends.done]
kind = "success"
"#
        ))
        .unwrap();
        let state = RunState::default();
        let key = NodeKey::new("step", 1);
        node.start(BuiltinStart {
            run: RUN,
            definition: &definition,
            state: &state,
            key: &key,
            try_number: 1,
            binding: Some(binding),
            facts: crate::runtime::RunFacts::default(),
            permit: Default::default(),
            mode: Default::default(),
            unattended_approvals: false,
        })?;
        wait()
    }

    fn give_back(&self, node: &GroupGiveBackNode, binding: &RunBinding) -> Result<Value, Failure> {
        Self::try_node(
            node,
            || node.wait_finished(1).remove(0).outcome,
            "group-give-back",
            binding,
        )
    }

    fn update(&self, binding: &RunBinding) -> Result<Value, Failure> {
        let store = Arc::new(GroupStore::local(writer(&self.base)));
        let node = GroupUpdateNode::new(
            Git::locate().expect("git is installed").isolated(),
            Arc::new(move |_| Ok(store.clone())),
            Arc::new(recorded),
        )
        .with_default_retries(1);
        Self::try_node(
            &node,
            || node.wait_finished(1).remove(0).outcome,
            "group-update",
            binding,
        )
    }

    /// The group's `task.toml` as it is now.
    fn task_file(&self) -> TaskFile {
        toml::from_str(&std::fs::read_to_string(self.task_dir().join("task.toml")).unwrap())
            .unwrap()
    }
}

fn recorded() -> Timestamp {
    "2030-01-02T03:04:05Z".parse().unwrap()
}

fn writer(base: &Path) -> Arc<bongos_project_repo::StateWriter> {
    let folder = base.join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let location = Location {
        id: "project-1".to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    };
    Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap())
}

fn group_task() -> TaskFile {
    let mut file = TaskFile::new("The group", Kind::PrShip);
    file.group_branch = Some(Box::new(GroupBranch {
        name: GROUP.to_string(),
        repository: None,
        landing: None,
        landing_retries: None,
        update_when_behind: None,
        design_workflow: None,
        finish_workflow: None,
        extra: Default::default(),
    }));
    file
}

/// The parents of `commit` in the remote, first parent first.
fn parents(world: &World, commit: &str) -> Vec<String> {
    git(&world.remote, &["rev-list", "--parents", "-n", "1", commit])
        .split_whitespace()
        .skip(1)
        .map(str::to_string)
        .collect()
}

#[test]
fn a_conflict_the_agent_resolves_in_the_tree_reaches_the_group_branch_through_the_give_back() {
    let world = World::new();
    let group = world.advance(GROUP, &world.first, "base.txt", "group\n");
    let main = world.advance("main", &world.first, "base.txt", "main\n");
    world.cut_run_tree();
    let binding = world.binding();

    let updated = world.update(&binding);
    assert_eq!(
        updated,
        Ok(json!({ "result": "conflict", "files": ["base.txt"] }))
    );
    assert_eq!(world.remote_tip(GROUP), group, "a conflict pushes nothing");

    // The agent: merges the fetched default branch in the run's tree, resolves and commits.
    let (merged, said) = git_status(&world.tree, &["merge", "--no-ff", "origin/main"]);
    assert!(!merged, "the merge stops on the conflict: {said}");
    std::fs::write(world.tree.join("base.txt"), "group and main\n").unwrap();
    git(&world.tree, &["add", "base.txt"]);
    git(&world.tree, &["commit", "-q", "--no-edit"]);
    let resolved = git(&world.tree, &["rev-parse", "HEAD"]);

    let node = world.node();
    let outcome = world.give_back(&node, &binding);

    let tip = world.remote_tip(GROUP);
    assert_eq!(
        outcome,
        Ok(json!({ "result": "given-back", "commit": tip }))
    );
    assert_eq!(parents(&world, &tip), [group, resolved]);
    assert!(
        world.is_ancestor(&main, &tip),
        "main is in the group branch"
    );
    assert_eq!(
        git(&world.remote, &["show", &format!("{tip}:base.txt")]),
        "group and main"
    );
    assert_eq!(world.remote_tip("main"), main, "main is never written");
}

#[test]
fn a_give_back_racing_a_landing_retries_once_on_the_new_head() {
    let world = World::new();
    world.cut_run_tree();
    let work = world.commit_in_tree("run.txt", "run\n");
    let binding = world.binding();
    let calls = Arc::new(AtomicUsize::new(0));
    let landed = Arc::new(Mutex::new(None::<String>));
    let node = {
        let (calls, landed) = (calls.clone(), landed.clone());
        let (seed, first) = (world.seed.clone(), world.first.clone());
        world.node().before_push(move || {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                // Another landing pushes between the give-back's fetch and its push.
                let head = advance_in(&seed, &first, "leaf.txt");
                *landed.lock().unwrap() = Some(head);
            }
        })
    };

    let outcome = world.give_back(&node, &binding);

    let tip = world.remote_tip(GROUP);
    assert_eq!(
        outcome,
        Ok(json!({ "result": "given-back", "commit": tip }))
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2, "one lost race, one retry");
    let landing = landed.lock().unwrap().clone().unwrap();
    assert_eq!(parents(&world, &tip), [landing, work]);
}

/// Moves the remote's group branch on from `parent` by a commit writing `file` (from the seed
/// clone at `seed`); the new head.
fn advance_in(seed: &Path, parent: &str, file: &str) -> String {
    git(seed, &["checkout", "-q", "--detach", parent]);
    std::fs::write(seed.join(file), format!("{file}\n")).unwrap();
    git(seed, &["add", file]);
    git(seed, &["commit", "-q", "-m", file]);
    let head = git(seed, &["rev-parse", "HEAD"]);
    git(
        seed,
        &[
            "push",
            "-q",
            "-f",
            "origin",
            &format!("{head}:refs/heads/{GROUP}"),
        ],
    );
    head
}

#[test]
fn a_give_back_past_the_retry_bound_halts_as_landing_contended_and_pushes_nothing() {
    let world = World::new();
    world.cut_run_tree();
    let work = world.commit_in_tree("run.txt", "run\n");
    let binding = world.binding();
    let calls = Arc::new(AtomicUsize::new(0));
    let last = Arc::new(Mutex::new(world.first.clone()));
    let node = {
        let (calls, last, seed) = (calls.clone(), last.clone(), world.seed.clone());
        world.node().before_push(move || {
            let index = calls.fetch_add(1, Ordering::SeqCst);
            let mut last = last.lock().unwrap();
            *last = advance_in(&seed, &last, &format!("leaf-{index}.txt"));
        })
    };

    let outcome = world.give_back(&node, &binding);

    let failure = outcome.unwrap_err();
    assert_eq!(failure.reason, FailureReason::LandingContended);
    assert_eq!(failure.class, FailureClass::Task);
    assert_eq!(failure.reason.label(), "landing contended");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "the first loss retries once"
    );
    let tip = world.remote_tip(GROUP);
    assert_eq!(tip, *last.lock().unwrap(), "the give-back pushed nothing");
    assert!(!world.is_ancestor(&work, &tip));
}

#[test]
fn a_give_back_with_no_new_commits_or_already_given_back_is_a_no_op() {
    let world = World::new();
    world.cut_run_tree();
    let binding = world.binding();

    let outcome = world.give_back(&world.node(), &binding);
    assert_eq!(outcome, Ok(json!({ "result": "up-to-date" })));
    assert_eq!(world.remote_tip(GROUP), world.first, "nothing was pushed");

    world.commit_in_tree("run.txt", "run\n");
    let given = world.give_back(&world.node(), &binding).unwrap();
    let tip = world.remote_tip(GROUP);
    assert_eq!(given, json!({ "result": "given-back", "commit": tip }));

    // Pushed, but the run did not end: a rerun of the give-back pushes nothing again.
    let again = world.give_back(&world.node(), &binding);
    assert_eq!(again, Ok(json!({ "result": "up-to-date", "commit": tip })));
    assert_eq!(world.remote_tip(GROUP), tip);
}

#[test]
fn a_give_back_writes_no_group_result_and_never_marks_the_group_done() {
    let world = World::new();
    world.cut_run_tree();
    world.commit_in_tree("run.txt", "run\n");
    let binding = world.binding();
    let before = std::fs::read_to_string(world.task_dir().join("task.toml")).unwrap();

    let outcome = world.give_back(&world.node(), &binding);

    assert_eq!(
        outcome.unwrap()["result"],
        json!("given-back"),
        "the give-back landed"
    );
    let file = world.task_file();
    assert_eq!(file.result, None);
    assert_ne!(file.status, Status::Done);
    assert_eq!(
        std::fs::read_to_string(world.task_dir().join("task.toml")).unwrap(),
        before,
        "the group's task file is untouched"
    );
}

#[test]
fn an_unreachable_remote_pushes_nothing_and_fails_as_the_environment() {
    let world = World::new();
    world.cut_run_tree();
    let work = world.commit_in_tree("run.txt", "run\n");
    let binding = world.binding();
    let missing = format!("file://{}", world.base.join("missing.git").display());
    git(&world.checkout, &["remote", "set-url", "origin", &missing]);

    let outcome = world.give_back(&world.node(), &binding);

    let failure = outcome.unwrap_err();
    assert_eq!(failure.reason, FailureReason::RemoteUnreachable);
    assert_eq!(failure.class, FailureClass::Environment);
    let tip = world.remote_tip(GROUP);
    assert_eq!(tip, world.first);
    assert!(!world.is_ancestor(&work, &tip), "nothing was pushed");
}

#[test]
fn every_landing_outcome_is_an_output_or_a_failure() {
    let key = NodeKey::new("give_back", 1);
    assert_eq!(
        finish_value(&key, &LandOutcome::Halted("lost 2 races".to_string()))
            .unwrap_err()
            .reason,
        FailureReason::LandingContended
    );
    assert_eq!(
        finish_value(
            &key,
            &LandOutcome::Conflict {
                files: vec!["a.txt".to_string()]
            }
        )
        .unwrap_err()
        .reason,
        FailureReason::MergeConflict
    );
    assert_eq!(
        finish_value(&key, &LandOutcome::Denied("no".to_string()))
            .unwrap_err()
            .reason,
        FailureReason::PermissionDenied
    );
    assert_eq!(
        finish_value(&key, &LandOutcome::NothingToLand("none".to_string())),
        Ok(json!({ "result": "up-to-date" }))
    );
}

#[test]
fn a_give_back_runs_git_from_the_trusted_checkout_not_the_run_tree() {
    let world = World::new();
    world.cut_run_tree();
    let binding = world.binding();
    let commit = world.commit_in_tree("run.txt", "run\n");
    // The agent wrote the run's tree: its `.git` now points nowhere, so git run there would fail.
    std::fs::write(world.tree.join(".git"), "gitdir: /nonexistent/tampered\n").unwrap();

    let outcome = world.give_back(&world.node(), &binding);
    let tip = world.remote_tip(GROUP);
    assert_eq!(
        outcome,
        Ok(json!({ "result": "given-back", "commit": tip }))
    );
    assert_eq!(parents(&world, &tip), [world.first.clone(), commit]);
}

#[test]
fn a_give_back_with_no_trusted_checkout_fails_instead_of_using_the_run_tree() {
    let world = World::new();
    world.cut_run_tree();
    world.commit_in_tree("run.txt", "run\n");
    let mut binding = world.binding();
    binding.checkout.worktree = None;

    let outcome = world.give_back(&world.node(), &binding);
    assert!(outcome.is_err(), "{outcome:?}");
    assert_eq!(world.remote_tip(GROUP), world.first, "nothing was pushed");
}
