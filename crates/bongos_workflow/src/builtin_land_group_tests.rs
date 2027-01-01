//! Tests of the `land-group` built-in: a bare git remote in a unique temporary directory, a clone
//! of it as the leaf's checkout, and a writer that records the results it is asked to write.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use bongos_project_repo::Git;
use bongos_work::group_landing::{LandOutcome, LandingChecksRun};
use bongos_work_model::{ResultKind, ResultState, TaskResult};
use bongos_workflow_model::definition::parse;
use bongos_workflow_model::inputs::{Input, InputValue};
use bongos_workflow_model::{Failure, FailureClass, FailureReason, NodeKey, RunState};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::builtin_land_group::{
    ChecksChoice, ChecksSource, LandGroupNode, NoChecks, ResultSeam, choose_checks, finish_value,
};
use crate::builtin_nodes::{BuiltinNode, BuiltinStart};
use crate::runtime::{RunBinding, RunSetup};
use crate::worktrees::{RunWorktree, TaskCheckout};

const RUN: &str = "01890a5d-ac96-774b-bcce-b30200000003";
const LEAF: &str = "01890a5d-0000-7000-8000-00000000000a";
const GROUP: &str = "group/feature";
const BRANCH: &str = "leaf";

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

struct World {
    _temp: TempDir,
    base: PathBuf,
    remote: PathBuf,
    seed: PathBuf,
    checkout: PathBuf,
    first: String,
    written: Arc<Mutex<Vec<(String, TaskResult)>>>,
}

impl World {
    /// A remote whose `main` and group branch hold one commit, and a clone of it whose branch
    /// `leaf` has a commit writing `leaf.txt` (`base.txt` too when `conflicting`).
    fn new(conflicting: bool) -> Self {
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
        git(&checkout, &["checkout", "-q", "-b", BRANCH]);
        std::fs::write(checkout.join("leaf.txt"), "leaf\n").unwrap();
        git(&checkout, &["add", "leaf.txt"]);
        if conflicting {
            std::fs::write(checkout.join("base.txt"), "leaf\n").unwrap();
            git(&checkout, &["add", "base.txt"]);
        }
        git(&checkout, &["commit", "-q", "-m", "leaf"]);
        Self {
            _temp: temp,
            base,
            remote,
            seed,
            checkout,
            first,
            written: Arc::default(),
        }
    }

    fn remote_tip(&self, branch: &str) -> String {
        git(
            &self.remote,
            &["rev-parse", &format!("refs/heads/{branch}")],
        )
    }

    /// Moves the remote's group branch on from `parent` by a commit writing `file`.
    fn advance_group(&self, parent: &str, file: &str, content: &str) -> String {
        git(&self.seed, &["checkout", "-q", "--detach", parent]);
        std::fs::write(self.seed.join(file), content).unwrap();
        git(&self.seed, &["add", file]);
        git(&self.seed, &["commit", "-q", "-m", file]);
        let head = git(&self.seed, &["rev-parse", "HEAD"]);
        git(
            &self.seed,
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

    fn seam(&self) -> ResultSeam {
        let written = self.written.clone();
        Arc::new(move |task, result| {
            written.lock().unwrap().push((task, result));
            async { Ok(()) }.boxed()
        })
    }

    fn node(&self) -> LandGroupNode {
        LandGroupNode::new(
            Git::locate().expect("git is installed").isolated(),
            self.seam(),
            Arc::new(|| "2030-01-02T03:04:05Z".parse().unwrap()),
        )
        .with_default_retries(0)
    }

    fn binding(&self, inputs: Vec<Input>) -> RunBinding {
        let run_dir = self.base.join("run");
        RunBinding {
            workflow: "ship".to_string(),
            task_id: LEAF.to_string(),
            task_dir: self.base.join("task"),
            run_dir: run_dir.clone(),
            attempt_dir: run_dir.clone(),
            worktree: RunWorktree {
                run_dir,
                path: self.checkout.clone(),
                branch: "run".to_string(),
                git_dir: self.checkout.join(".git"),
            },
            checkout: TaskCheckout {
                slug: "leaf".to_string(),
                worktree: Some(self.checkout.clone()),
                branch: Some(BRANCH.to_string()),
            },
            inputs,
            setup: RunSetup::default(),
        }
    }

    fn try_land(&self, node: &LandGroupNode, inputs: Vec<Input>) -> Result<Value, Failure> {
        let binding = self.binding(inputs);
        let definition = parse(
            r#"
schema = 1
name = "t"
start = "land"

[nodes.land]
kind = "program"
use = "land-group"
output = { result = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#,
        )
        .unwrap();
        let state = RunState::default();
        let key = NodeKey::new("land", 1);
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

fn name_input() -> Input {
    Input {
        name: "group".to_string(),
        value: Some(InputValue::Text(GROUP.to_string())),
        source: "task.group_branch.name".to_string(),
        missing: false,
    }
}

/// Landing checks that run a hook, then pass.
struct HookChecks(Box<dyn Fn() + Send + Sync>);

impl LandingChecksRun for HookChecks {
    fn run<'a>(&'a self, _tree: &'a Path) -> BoxFuture<'a, Result<(), String>> {
        (self.0)();
        async { Ok(()) }.boxed()
    }
}

#[test]
fn a_leaf_lands_on_the_group_branch_and_its_result_is_written() {
    let world = World::new(false);

    let outcome = world.try_land(&world.node(), vec![name_input()]);

    let head = world.remote_tip(GROUP);
    assert_eq!(
        outcome,
        Ok(json!({ "result": "landed", "group_branch": GROUP, "commit": head }))
    );
    let parents = git(&world.remote, &["rev-list", "--parents", "-n", "1", &head]);
    let leaf = git(&world.checkout, &["rev-parse", BRANCH]);
    assert_eq!(parents, format!("{head} {} {leaf}", world.first));
    let written = world.written.lock().unwrap();
    assert_eq!(written.len(), 1);
    assert_eq!(written[0].0, LEAF);
    assert_eq!(written[0].1.kind, ResultKind::Branch);
    assert_eq!(written[0].1.state, Some(ResultState::Merged));
    let landed = written[0].1.landed().expect("landed is recorded");
    assert_eq!((landed.into.as_str(), landed.commit), (GROUP, head));
}

#[test]
fn a_conflict_outputs_conflict_and_pushes_and_writes_nothing() {
    let world = World::new(true);
    let group = world.advance_group(&world.first, "base.txt", "group\n");

    let outcome = world.try_land(&world.node(), vec![name_input()]);

    assert_eq!(
        outcome,
        Ok(json!({ "result": "conflict", "group_branch": GROUP }))
    );
    assert_eq!(world.remote_tip(GROUP), group);
    assert!(world.written.lock().unwrap().is_empty());
}

#[test]
fn a_landing_that_loses_more_races_than_it_tolerates_halts_as_landing_contended() {
    let world = World::new(false);
    // The group branch moves while the checks run on the merged tree, so the push loses.
    let seed = world.seed.clone();
    let first = world.first.clone();
    let remote = world.remote.clone();
    let counter = Arc::new(Mutex::new(0));
    let checks = HookChecks(Box::new(move || {
        let mut count = counter.lock().unwrap();
        *count += 1;
        let file = format!("race{count}.txt");
        let parent = git(&remote, &["rev-parse", &format!("refs/heads/{GROUP}")]);
        git(&seed, &["checkout", "-q", "--detach", &first]);
        git(&seed, &["fetch", "-q", "origin", GROUP]);
        git(&seed, &["checkout", "-q", "--detach", &parent]);
        std::fs::write(seed.join(&file), "x\n").unwrap();
        git(&seed, &["add", &file]);
        git(&seed, &["commit", "-q", "-m", &file]);
        git(
            &seed,
            &["push", "-q", "origin", &format!("HEAD:refs/heads/{GROUP}")],
        );
    }));
    let node = world.node().with_checks(Arc::new(checks));

    let failure = world
        .try_land(&node, vec![name_input()])
        .expect_err("the landing halts");

    assert_eq!(failure.reason, FailureReason::LandingContended);
    assert_eq!(failure.class, FailureClass::Task);
    assert!(world.written.lock().unwrap().is_empty());
}

/// Landing checks that fail with `message`.
struct FailingChecks(&'static str);

impl LandingChecksRun for FailingChecks {
    fn run<'a>(&'a self, _tree: &'a Path) -> BoxFuture<'a, Result<(), String>> {
        let message = self.0.to_string();
        async move { Err(message) }.boxed()
    }
}

/// A source that records the tasks it is asked about and answers `answer`.
fn source_of(
    asked: Arc<Mutex<Vec<String>>>,
    answer: impl Fn() -> Result<Arc<dyn LandingChecksRun>, String> + Send + Sync + 'static,
) -> ChecksSource {
    Arc::new(move |task| {
        asked.lock().unwrap().push(task);
        let answer = answer();
        async move { answer }.boxed()
    })
}

#[test]
fn a_leaf_runs_the_checks_its_source_chooses_for_it() {
    let world = World::new(false);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let source = source_of(asked.clone(), || Ok(Arc::new(FailingChecks("red"))));
    let node = world.node().with_checks_source(source);

    let failure = world
        .try_land(&node, vec![name_input()])
        .expect_err("the check fails the landing");

    assert_eq!(failure.reason, FailureReason::ChecksNotSatisfied);
    assert!(failure.detail.contains("red"), "{}", failure.detail);
    assert_eq!(*asked.lock().unwrap(), vec![LEAF.to_string()]);
    assert_eq!(world.remote_tip(GROUP), world.first);
    assert!(world.written.lock().unwrap().is_empty());
}

#[test]
fn checks_that_cannot_be_chosen_stop_the_landing() {
    let world = World::new(false);
    let source = source_of(Arc::default(), || {
        Err("the project is not open here".to_string())
    });
    let node = world.node().with_checks_source(source);

    let failure = world
        .try_land(&node, vec![name_input()])
        .expect_err("the landing stops");

    assert_eq!(failure.reason, FailureReason::ChecksNotSatisfied);
    assert!(failure.detail.contains("not open"), "{}", failure.detail);
    assert_eq!(world.remote_tip(GROUP), world.first);
}

#[test]
fn a_source_that_chooses_no_checks_lets_the_leaf_land() {
    let world = World::new(false);
    let source = source_of(Arc::default(), || Ok(Arc::new(NoChecks)));
    let node = world.node().with_checks_source(source);

    let outcome = world.try_land(&node, vec![name_input()]);

    let head = world.remote_tip(GROUP);
    assert_eq!(
        outcome,
        Ok(json!({ "result": "landed", "group_branch": GROUP, "commit": head }))
    );
}

#[test]
fn the_installed_source_is_used_and_none_installed_runs_no_checks() {
    let tree = Path::new("/nonexistent");
    let installed = ChecksChoice::Installed(Arc::default());
    let none = choose_checks(&installed, None, LEAF);
    assert_eq!(futures::executor::block_on(none.run(tree)), Ok(()));

    let asked = Arc::new(Mutex::new(Vec::new()));
    let source = source_of(asked.clone(), || Ok(Arc::new(FailingChecks("red"))));
    let chosen = choose_checks(&installed, Some(source), LEAF);
    assert_eq!(
        futures::executor::block_on(chosen.run(tree)),
        Err("red".to_string())
    );
    assert_eq!(*asked.lock().unwrap(), vec![LEAF.to_string()]);

    let fixed = choose_checks(
        &ChecksChoice::Fixed(Arc::new(NoChecks)),
        Some(source_of(Arc::default(), || Err("unused".to_string()))),
        LEAF,
    );
    assert_eq!(futures::executor::block_on(fixed.run(tree)), Ok(()));
}

#[test]
fn a_source_set_after_the_node_was_made_is_read_by_its_next_start() {
    let world = World::new(false);
    let wiring = Arc::new(crate::extensions::EngineWiring::new());
    let node = world.node().with_wiring(wiring.clone());
    let asked = Arc::new(Mutex::new(Vec::new()));
    wiring.set_checks_source(source_of(asked.clone(), || {
        Ok(Arc::new(FailingChecks("red")))
    }));

    let failure = world
        .try_land(&node, vec![name_input()])
        .expect_err("the source set later fails the landing");

    assert_eq!(failure.reason, FailureReason::ChecksNotSatisfied);
    assert_eq!(*asked.lock().unwrap(), vec![LEAF.to_string()]);
}

#[test]
fn a_task_in_no_group_is_refused() {
    let world = World::new(false);

    let failure = world.try_land(&world.node(), Vec::new()).unwrap_err();

    assert_eq!(failure.reason, FailureReason::ProgramResultInvalid);
}

#[test]
fn every_outcome_is_an_output_or_a_failure_with_its_reason() {
    let key = NodeKey::new("land", 1);
    let halted = finish_value(
        &key,
        &LandOutcome::Halted("lost 2 races".to_string()),
        GROUP,
    );
    assert_eq!(halted.unwrap_err().reason, FailureReason::LandingContended);
    let unreachable = finish_value(
        &key,
        &LandOutcome::RemoteUnreachable("down".to_string()),
        GROUP,
    );
    assert_eq!(
        unreachable.unwrap_err().reason,
        FailureReason::RemoteUnreachable
    );
    let checks = finish_value(&key, &LandOutcome::CheckFailed("red".to_string()), GROUP);
    assert_eq!(
        checks.unwrap_err().reason,
        FailureReason::ChecksNotSatisfied
    );
    let denied = finish_value(&key, &LandOutcome::Denied("no".to_string()), GROUP);
    assert_eq!(denied.unwrap_err().reason, FailureReason::PermissionDenied);
    let nothing = finish_value(&key, &LandOutcome::NothingToLand("none".to_string()), GROUP);
    assert_eq!(nothing.unwrap_err().reason, FailureReason::NoProgress);
}
