//! Tests of a group run: a task run on a branch-owning group, in a fresh tree cut from the group
//! branch as the remote has it. It names no todo, its workflow comes from the request, it must
//! give the run back with `group-give-back` (its merge node), and its end opens no run-end gate
//! and completes no todo. Every other run on a group, and every other task run naming a base,
//! is refused as before. A child of the lifecycle tests, so it shares their world and runner;
//! the remote is a bare repository in the test's own temporary directory.

use std::process::Command;

use bongos_work_model::GroupBranch;
use bongos_workflow_model::parse;
use gpui::TestAppContext;

use super::*;
use crate::gate_policy::{FixedGateRules, GateRules};
use crate::lifecycle::StartSubject;
use crate::task_link::{
    DEPLOY_GATE, Finale, MERGE_GATE, REFUSED_GATE, TODO_GATE, has_group_give_back,
};
use crate::test_world::{auto_runner, linked};

const BRANCH_GROUP: &str = "branch-group-id";
const GROUP_BRANCH: &str = "group/parser";

/// A group workflow: one agent node, then the give-back. It reads the group branch's name.
const GIVE: &str = r#"
schema = 1
name = "give"
start = "work"

[inputs]
group = { type = "text", from = "task.group_branch.name", required = true }

[nodes.work]
kind = "agent"
prompt = "work.md"
output = { summary = { type = "text" } }
routes = [{ to = "give" }]

[nodes.give]
kind = "program"
use = "group-give-back"
output = { result = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// Runs git in `dir` with no user or system configuration, and returns its trimmed output.
// Blocking is fine here: the fixtures are made before the steps of a test.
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

/// Adds a childless branch-owning group with no todos to the world's project, and the `give`
/// workflow to its profile.
fn add_branch_group(world: &mut World) {
    let mut file = TaskFile::new("Parser group", Kind::Other);
    file.id = BRANCH_GROUP.to_string();
    file.base = Some("main".to_string());
    file.group_branch = Some(Box::new(GroupBranch {
        name: GROUP_BRANCH.to_string(),
        repository: None,
        landing: None,
        landing_retries: None,
        update_when_behind: None,
        design_workflow: None,
        finish_workflow: None,
        extra: Default::default(),
    }));
    let dir = world.tree.projects[0].task.dir.join("tasks").join("parser");
    world.tree.projects[0]
        .task
        .children
        .push(task(dir, file, Vec::new()));
    write_definition(world.profile(), "give", GIVE);
}

/// A start of `workflow` on `task` in a fresh tree of `repo` based on `base`.
fn on_base(task: &str, workflow: &str, repo: &Path, base: &str) -> StartRequest {
    StartRequest {
        workflow: Some(workflow.to_string()),
        tree: RunTree::Fresh {
            repo: Some(repo.to_path_buf()),
            base: Some(base.to_string()),
            merge_into: None,
        },
        ..StartRequest::new(task)
    }
}

/// A bare remote whose `main` and group branch differ, and a clone of it whose local group
/// branch is stale (at `main`): the remote group head, and the clone.
fn remote_fixture(root: &Path) -> (String, PathBuf) {
    let remote = root.join("remote.git");
    let seed = root.join("seed");
    git(root, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
    fs::create_dir_all(&seed).unwrap();
    git(&seed, &["init", "-q", "-b", "main"]);
    fs::write(seed.join("base.txt"), "base\n").unwrap();
    git(&seed, &["add", "base.txt"]);
    git(&seed, &["commit", "-q", "-m", "first"]);
    let url = format!("file://{}", remote.display());
    git(&seed, &["remote", "add", "origin", &url]);
    git(&seed, &["push", "-q", "origin", "main"]);
    git(root, &["clone", "-q", &url, "checkout"]);
    let checkout = root.join("checkout");
    git(&checkout, &["branch", GROUP_BRANCH, "main"]);
    // The group branch moves on, on the remote only.
    fs::write(seed.join("design.md"), "design\n").unwrap();
    git(&seed, &["add", "design.md"]);
    git(&seed, &["commit", "-q", "-m", "design"]);
    git(
        &seed,
        &[
            "push",
            "-q",
            "origin",
            &format!("HEAD:refs/heads/{GROUP_BRANCH}"),
        ],
    );
    let head = git(&seed, &["rev-parse", "HEAD"]);
    (head, checkout)
}

fn git_worktrees(world: &World) -> GitWorktrees {
    let home = world.root.join("home");
    fs::create_dir_all(&home).unwrap();
    GitWorktrees {
        git: Git::new("git")
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1"),
        free_space: Arc::new(|_| None),
    }
}

#[test]
fn a_group_run_starts_on_a_childless_branch_group_at_the_remote_group_head() {
    let mut world = World::new();
    add_branch_group(&mut world);
    let (head, checkout) = remote_fixture(&world.root);
    let worktrees = git_worktrees(&world);
    let mut lifecycle = Lifecycle::new(FakeRunner::new(), Box::new(worktrees), world.settings());

    let run = world
        .start(
            &mut lifecycle,
            on_base(BRANCH_GROUP, "give", &checkout, GROUP_BRANCH),
        )
        .unwrap();

    let record = lifecycle.record(&run).unwrap();
    assert_eq!(record.todo, None, "a group run names no todo");
    assert_eq!(record.task_id, BRANCH_GROUP);
    assert_eq!(
        record.tree,
        Some(RunTreeRecord::Repository {
            repo: checkout.clone(),
            base: GROUP_BRANCH.to_string(),
            merge_into: None,
        })
    );
    let group = record
        .inputs
        .iter()
        .find(|input| input.name == "group")
        .unwrap();
    assert_eq!(group.source, "task.group_branch.name");
    assert_eq!(
        group.value,
        Some(InputValue::Text(GROUP_BRANCH.to_string()))
    );
    assert!(
        record
            .inputs
            .iter()
            .all(|input| !input.source.starts_with("todo.")),
        "the inputs read no todo"
    );

    // The tree is at the remote group head, not at the stale local branch.
    let tree = lifecycle.worktree(&run).unwrap().clone();
    assert_eq!(git(&tree.path, &["rev-parse", "HEAD"]), head);
    assert!(tree.path.join("design.md").is_file());
    assert!(
        tree.branch.starts_with(&format!("{GROUP_BRANCH}-run-")),
        "{}",
        tree.branch
    );
    assert_eq!(git(&tree.path, &["branch", "--show-current"]), tree.branch);
    assert_ne!(
        git(&checkout, &["rev-parse", GROUP_BRANCH]),
        head,
        "the local group branch was neither read nor moved"
    );
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Queued));
}

#[test]
fn a_group_run_on_an_unreachable_remote_makes_no_tree_and_no_record() {
    let mut world = World::new();
    add_branch_group(&mut world);
    let (_, checkout) = remote_fixture(&world.root);
    let missing = format!("file://{}", world.root.join("missing.git").display());
    git(&checkout, &["remote", "set-url", "origin", &missing]);
    let worktrees = git_worktrees(&world);
    let mut lifecycle = Lifecycle::new(FakeRunner::new(), Box::new(worktrees), world.settings());

    let refusal = world
        .start(
            &mut lifecycle,
            on_base(BRANCH_GROUP, "give", &checkout, GROUP_BRANCH),
        )
        .unwrap_err();

    assert_eq!(refusal.kind, RefusalKind::Io);
    assert!(
        refusal.message.contains("remote unreachable"),
        "{}",
        refusal.message
    );
    let group_dir = world.tree.projects[0].task.children[1].dir.clone();
    assert!(!group_dir.join("runs").exists(), "no run was recorded");
    assert!(
        !checkout.join(".bongos-worktrees").exists(),
        "no run tree was made"
    );
}

#[test]
fn a_todo_run_on_a_group_still_gets_groups_have_no_todos() {
    let mut world = World::new();
    add_branch_group(&mut world);
    let mut lifecycle = world.lifecycle();
    let repo = world.root.join("task-worktree");
    let groups_have_no_todos = |result: Result<String, crate::lifecycle::Refusal>| {
        let refusal = result.unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::Group);
        assert_eq!(
            refusal.to_string(),
            "Groups have no todos. Pick a leaf, or use `task: run`."
        );
    };

    // The task's own tree, as every todo run.
    groups_have_no_todos(world.start(&mut lifecycle, with_workflow_on(BRANCH_GROUP, "give")));
    // The group's own branch, but for a todo.
    let mut request = on_base(BRANCH_GROUP, "give", &repo, GROUP_BRANCH);
    request.subject = StartSubject::Task {
        id: BRANCH_GROUP.to_string(),
        todo_index: Some(0),
    };
    groups_have_no_todos(world.start(&mut lifecycle, request));
    // A group with no branch of its own, on any base.
    groups_have_no_todos(world.start(&mut lifecycle, StartRequest::new(GROUP)));
}

fn with_workflow_on(task: &str, workflow: &str) -> StartRequest {
    StartRequest {
        workflow: Some(workflow.to_string()),
        ..StartRequest::new(task)
    }
}

#[test]
fn any_other_task_run_naming_a_base_is_still_refused() {
    let mut world = World::new();
    add_branch_group(&mut world);
    let mut lifecycle = world.lifecycle();
    let repo = world.root.join("task-worktree");
    let mut unsupported = |request: StartRequest| {
        let refusal = world.start(&mut lifecycle, request).unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::Unsupported, "{refusal}");
        assert_eq!(
            refusal.message,
            "A task run makes its worktree from the task's own repository and branch."
        );
    };

    // A leaf naming the group branch.
    unsupported(on_base(LEAF, "give", &repo, GROUP_BRANCH));
    // The branch group on another base.
    unsupported(on_base(BRANCH_GROUP, "give", &repo, "main"));
    // The branch group on its branch, with a branch to merge into.
    unsupported(StartRequest {
        tree: RunTree::Fresh {
            repo: Some(repo.clone()),
            base: Some(GROUP_BRANCH.to_string()),
            merge_into: Some("main".to_string()),
        },
        ..with_workflow_on(BRANCH_GROUP, "give")
    });
    // A group with no branch of its own, on a base.
    unsupported(on_base(GROUP, "give", &repo, GROUP_BRANCH));
    // The branch group with a repository and no base.
    unsupported(StartRequest {
        tree: RunTree::Fresh {
            repo: Some(repo),
            base: None,
            merge_into: None,
        },
        ..with_workflow_on(BRANCH_GROUP, "give")
    });
}

#[test]
fn a_group_workflow_with_no_group_give_back_is_refused_at_start() {
    let mut world = World::new();
    add_branch_group(&mut world);
    let mut lifecycle = world.lifecycle();
    let repo = world.root.join("task-worktree");

    let refusal = world
        .start(
            &mut lifecycle,
            on_base(BRANCH_GROUP, "single", &repo, GROUP_BRANCH),
        )
        .unwrap_err();

    assert_eq!(refusal.kind, RefusalKind::Invalid);
    assert_eq!(
        refusal.message,
        "a group workflow must end with group-give-back"
    );
    let group_dir = world.tree.projects[0].task.children[1].dir.clone();
    assert!(!group_dir.join("runs").exists(), "nothing was written");
    assert!(!world.root.join("runs").exists(), "no tree was made");

    // With no workflow named there is no todo to name one.
    let mut request = on_base(BRANCH_GROUP, "give", &repo, GROUP_BRANCH);
    request.workflow = None;
    let refusal = world.start(&mut lifecycle, request).unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::UnknownWorkflow);
}

#[test]
fn finale_counts_group_give_back_as_the_merge_node() {
    let definition = parse(GIVE).unwrap();
    assert!(has_group_give_back(&definition));
    let finale = Finale::read(&definition, None, None, false);
    assert!(finale.merge_node, "the give-back is the run's merge node");
    assert!(!finale.ship_todo, "a run with no todo has no ships todo");
    assert!(!finale.may_skip_merge_gate());
    assert!(!finale.needs_deploy_gate());

    let single = parse(SINGLE).unwrap();
    assert!(!has_group_give_back(&single));
    assert!(!Finale::read(&single, None, None, true).merge_node);
}

/// Runs `give` as a group run through the engine and checks it ends succeeded with no run-end
/// gate opened and no task written, with unattended approvals switched on or not.
fn group_run_ends_with_no_run_end_gate(unattended: bool, cx: &mut TestAppContext) {
    let mut world = World::new();
    add_branch_group(&mut world);
    let mut runner = auto_runner();
    runner.script("give", serde_json::json!({ "result": "landed" }));
    let linked = linked(&world, runner, cx);
    if unattended {
        let source = FixedGateRules::new(GateRules::Read(Vec::new()));
        source.set_unattended(Some("0123456789abcdef0123"));
        linked
            .engine
            .lifecycle()
            .runtime_mut()
            .set_gate_rules(Box::new(source));
    }
    let repo = world.root.join("task-worktree");
    let run = linked.start(on_base(BRANCH_GROUP, "give", &repo, GROUP_BRANCH), cx);
    linked.drive(cx);

    let state = linked.engine.lifecycle().state(&run).unwrap();
    assert_eq!(
        linked.status(&run),
        RunStatus::Succeeded,
        "{:?}",
        state.ended
    );
    assert_eq!(linked.finished(&run), ["work", "give"]);
    assert!(linked.open_gates(&run).is_empty());
    let engine_gates = [MERGE_GATE, TODO_GATE, REFUSED_GATE, DEPLOY_GATE];
    assert!(
        state
            .closed_gates
            .iter()
            .all(|closed| !engine_gates.contains(&closed.key.node.as_str())),
        "no run-end gate opened: {:?}",
        state.closed_gates
    );
    assert!(state.decisions.is_empty(), "nothing was decided by policy");
    assert!(linked.merges.lock().unwrap().is_empty(), "nothing merged");
    assert!(
        linked.writes.changes.lock().unwrap().is_empty(),
        "no todo was started or completed"
    );
}

#[gpui::test]
fn a_group_run_ends_succeeded_with_no_run_end_gate(cx: &mut TestAppContext) {
    group_run_ends_with_no_run_end_gate(false, cx);
}

#[gpui::test]
fn a_group_run_ends_succeeded_with_no_run_end_gate_under_unattended_approvals(
    cx: &mut TestAppContext,
) {
    group_run_ends_with_no_run_end_gate(true, cx);
}

#[gpui::test]
fn only_a_group_run_may_settle_with_no_todo(cx: &mut TestAppContext) {
    let mut world = World::new();
    add_branch_group(&mut world);
    let linked = linked(&world, auto_runner(), cx);
    let repo = world.root.join("task-worktree");
    let group_run = linked.start(on_base(BRANCH_GROUP, "give", &repo, GROUP_BRANCH), cx);
    let todo_run = linked.start(StartRequest::new(LEAF), cx);

    let settles =
        |run: &str, cx: &mut TestAppContext| cx.update(|cx| linked.engine.can_settle(run, cx));
    assert!(
        settles(&group_run, cx),
        "a group run has no todo and settles"
    );
    assert!(settles(&todo_run, cx), "a todo run settles");

    // A record that is no group run's but names no todo is not settled, as before.
    linked.engine.lifecycle().clear_todo_for_test(&todo_run);
    assert!(!settles(&todo_run, cx), "a non-group run with no todo");
    assert!(settles(&group_run, cx));
}
