//! Tests of the `group-update` built-in: a bare git remote in a unique temporary directory, a
//! clone of it as the group's checkout, and the group's run records kept in a local state store.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use bongos_project_repo::{Git, Location, StateApplyHooks, StateStore};
use bongos_work::group_store::GroupStore;
use bongos_work::group_update::UpdateOutcome;
use bongos_work_model::groups::{self, GroupRecord, UpdateRequest};
use bongos_work_model::{GroupBranch, Kind, TaskFile, Timestamp};
use bongos_workflow_model::definition::parse;
use bongos_workflow_model::inputs::{Input, InputValue};
use bongos_workflow_model::{Failure, FailureClass, FailureReason, NodeKey, RunState};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::builtin_group_update::{GroupUpdateNode, finish_value};
use crate::builtin_nodes::{BuiltinNode, BuiltinStart};
use crate::runtime::{RunBinding, RunSetup, TaskSource};
use crate::worktrees::{RunWorktree, TaskCheckout};

const RUN: &str = "01890a5d-ac96-774b-bcce-b30200000002";
const GROUP_ID: &str = "01890a5d-0000-7000-8000-000000000009";
const GROUP: &str = "group/feature";

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn requested() -> Timestamp {
    at("2030-01-01T00:00:00Z")
}

fn recorded() -> Timestamp {
    at("2030-01-02T03:04:05Z")
}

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

struct World {
    _temp: TempDir,
    base: PathBuf,
    remote: PathBuf,
    seed: PathBuf,
    checkout: PathBuf,
    first: String,
    store: Arc<GroupStore>,
}

impl World {
    /// A remote whose `main` and group branch hold one commit, a clone of it, and a group record
    /// with a pending update request.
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
        let store = Arc::new(GroupStore::local(writer(&base)));
        smol::block_on(store.apply(GROUP_ID, |record| {
            groups::update_requested(record, UpdateRequest { at: requested() })
        }))
        .unwrap()
        .unwrap();
        Self {
            _temp: temp,
            base,
            remote,
            seed,
            checkout,
            first,
            store,
        }
    }

    fn remote_tip(&self, branch: &str) -> String {
        git(
            &self.remote,
            &["rev-parse", &format!("refs/heads/{branch}")],
        )
    }

    /// Moves the remote's `branch` on from `parent` by a commit writing `file`; the new head.
    fn advance(&self, branch: &str, parent: &str, file: &str, content: &str) -> String {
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

    fn record(&self) -> GroupRecord {
        smol::block_on(self.store.read(GROUP_ID)).unwrap()
    }

    fn node(&self) -> GroupUpdateNode {
        let store = self.store.clone();
        GroupUpdateNode::new(
            Git::locate().expect("git is installed").isolated(),
            Arc::new(move |_| Ok(store.clone())),
            Arc::new(recorded),
        )
        .with_default_retries(1)
    }

    fn binding(&self, inputs: Vec<Input>, task: Option<TaskFile>) -> RunBinding {
        let run_dir = self.base.join("run");
        RunBinding {
            workflow: "update".to_string(),
            task_id: GROUP_ID.to_string(),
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
                slug: "group".to_string(),
                worktree: Some(self.checkout.clone()),
                branch: None,
            },
            inputs,
            setup: RunSetup {
                task_source: task.map(|file| TaskSource {
                    task_toml: self.base.join("task").join("task.toml"),
                    file,
                    parent_goal: None,
                }),
                ..Default::default()
            },
        }
    }

    /// One try of the node over `binding`, and what it ended in.
    fn try_update(&self, binding: &RunBinding) -> Result<Value, Failure> {
        let node = self.node();
        let definition = parse(
            r#"
schema = 1
name = "t"
start = "update"

[nodes.update]
kind = "program"
use = "group-update"
output = { result = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#,
        )
        .unwrap();
        let state = RunState::default();
        let key = NodeKey::new("update", 1);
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
        node.wait_finished(1).remove(0).outcome
    }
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

fn name_input(value: &str) -> Input {
    Input {
        name: "group".to_string(),
        value: Some(InputValue::Text(value.to_string())),
        source: "task.group_branch.name".to_string(),
        missing: false,
    }
}

#[test]
fn an_up_to_date_branch_outputs_up_to_date_and_clears_the_request() {
    let world = World::new();
    assert!(world.record().update.is_some());

    let outcome = world.try_update(&world.binding(Vec::new(), Some(group_task())));

    assert_eq!(outcome, Ok(json!({ "result": "up-to-date" })));
    assert_eq!(world.remote_tip(GROUP), world.first);
    let record = world.record();
    assert_eq!(record.update, None, "the request was taken");
    assert_eq!(record.last_update_at, Some(recorded()));
}

#[test]
fn a_behind_branch_outputs_merged_with_the_merge_commit() {
    let world = World::new();
    let main = world.advance("main", &world.first, "m.txt", "m\n");

    let outcome = world.try_update(&world.binding(vec![name_input(GROUP)], None));

    let head = world.remote_tip(GROUP);
    assert_eq!(outcome, Ok(json!({ "result": "merged", "oid": head })));
    let parents = git(&world.remote, &["rev-list", "--parents", "-n", "1", &head]);
    assert_eq!(parents, format!("{head} {} {main}", world.first));
    let record = world.record();
    assert_eq!(record.update, None);
    assert_eq!(record.last_update_at, Some(recorded()));
}

#[test]
fn a_conflict_routes_conflict_with_the_files_and_pushes_nothing() {
    let world = World::new();
    let group = world.advance(GROUP, &world.first, "base.txt", "group\n");
    world.advance("main", &world.first, "base.txt", "main\n");

    let outcome = world.try_update(&world.binding(Vec::new(), Some(group_task())));

    assert_eq!(
        outcome,
        Ok(json!({ "result": "conflict", "files": ["base.txt"] }))
    );
    assert_eq!(world.remote_tip(GROUP), group);
    let record = world.record();
    assert_eq!(record.update, None, "the request was taken at the start");
    assert_eq!(record.last_update_at, None, "a conflict leaves it behind");
}

#[test]
fn an_unreachable_remote_fails_as_the_environment_with_the_request_cleared_at_start() {
    let world = World::new();
    let missing = format!("file://{}", world.base.join("missing.git").display());
    git(&world.checkout, &["remote", "set-url", "origin", &missing]);

    let outcome = world.try_update(&world.binding(Vec::new(), Some(group_task())));

    let failure = outcome.unwrap_err();
    assert_eq!(failure.reason, FailureReason::RemoteUnreachable);
    assert_eq!(failure.class, FailureClass::Environment);
    let record = world.record();
    assert_eq!(
        record.update, None,
        "the request was taken before the fetch failed"
    );
    assert_eq!(record.last_update_at, None);
}

#[test]
fn a_run_with_no_trusted_checkout_fails_and_never_reads_git_from_the_run_tree() {
    let world = World::new();
    let mut binding = world.binding(Vec::new(), Some(group_task()));
    binding.checkout.worktree = None;

    let outcome = world.try_update(&binding);

    let failure = outcome.unwrap_err();
    assert_eq!(failure.reason, FailureReason::WorktreeUnavailable);
    assert!(
        failure.detail.contains("no trusted checkout"),
        "{}",
        failure.detail
    );
    assert!(world.record().update.is_some(), "no update started");
}

#[test]
fn a_task_with_no_group_branch_is_refused_and_keeps_its_request() {
    let world = World::new();

    let outcome = world.try_update(&world.binding(Vec::new(), None));

    let failure = outcome.unwrap_err();
    assert_eq!(failure.reason, FailureReason::ProgramResultInvalid);
    assert!(world.record().update.is_some(), "no update started");
}

#[test]
fn every_outcome_is_an_output_or_a_failure() {
    let key = NodeKey::new("update", 1);
    assert_eq!(
        finish_value(
            &key,
            &UpdateOutcome::Halted(format!("updating {GROUP} lost 2 races"))
        ),
        Ok(json!({ "result": "halted", "message": "updating group/feature lost 2 races" }))
    );
    assert_eq!(
        finish_value(
            &key,
            &UpdateOutcome::Conflict {
                files: vec!["a.txt".to_string()]
            }
        ),
        Ok(json!({ "result": "conflict", "files": ["a.txt"] }))
    );
    let denied = finish_value(&key, &UpdateOutcome::Denied("no".to_string())).unwrap_err();
    assert_eq!(denied.reason, FailureReason::PermissionDenied);
    let failed = finish_value(&key, &UpdateOutcome::Failed("broken".to_string())).unwrap_err();
    assert_eq!(failed.reason, FailureReason::WorktreeUnavailable);
}
