//! Tests of `Lifecycle::start`: its refusals in order with their fix, the second start and the
//! restart that a held task refuses, the records a start writes, and starts in a lane tree.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use bongos_work::registry_engine::LiveModesRegistry;
use bongos_workflow_model::layers::DEFINITION_FILE;
use bongos_workflow_model::record::{RepoTree, StartedBy};
use bongos_workflow_model::{
    Event, InputValue, LaneRef, LayerDirs, NodeKey, RunSubject, RunToml, RunTreeRecord,
    UnattendedChoice, UnattendedSource,
};
use gpui::TestAppContext;
use settings::{Settings as _, SettingsStore};

use crate::WorkflowsSettings;
use crate::engine::{EngineRunner, WorkflowEngine};
use crate::lifecycle::{
    GitWorktrees, Lifecycle, Offer, RefusalKind, RunStatus, RunTree, StartContext, StartRequest,
    WorkflowEvent, attempt_dir, definition_copy_dir, hash_dir,
};
use crate::lifecycle_tests::started_nodes;
use crate::runtime::fake::FakeRunner;
use crate::test_world::*;
use crate::worktrees::{RunWorktree, TaskCheckout, WorktreeError};

#[test]
fn start_refusals_come_in_order_with_their_fix() {
    let mut world = World::new();
    let mut lifecycle = world.lifecycle();
    let text = |result: Result<String, crate::lifecycle::Refusal>| {
        let refusal = result.unwrap_err();
        (refusal.kind, refusal.to_string())
    };

    // A group, before anything else.
    assert_eq!(
        text(world.start(&mut lifecycle, StartRequest::new(GROUP))),
        (
            RefusalKind::Group,
            "Groups have no todos. Pick a leaf, or use `task: run`.".to_string()
        )
    );

    // Every later problem at once; each fix uncovers the next refusal, in the documented order.
    world.leaf_file().todos[1].state = TodoState::Done;
    world.leaf_file().todos[1].workflow = Some("missing".to_string());
    world.checks = Checks {
        agent: Some("Install Claude Code, then log in".to_string()),
        interpreter: Some("install Python 3.8+ or set workflows.programs.python".to_string()),
        mcp: Some(BTreeSet::new()),
    };
    *world.worktree_error.lock().unwrap() = Some(WorktreeError::LowDiskSpace {
        location: PathBuf::from("/runs"),
        free_mb: 10,
        min_mb: 2048,
    });
    world.leaf_file().worktree = None;

    assert_eq!(
        text(world.start(&mut lifecycle, StartRequest::new(LEAF))),
        (
            RefusalKind::NoOpenTodo,
            "This task has no open todo for a workflow to complete. Add one (todo: add), or \
             reopen one."
                .to_string()
        )
    );
    world.leaf_file().todos[1].state = TodoState::Open;

    let reported = ActiveRun {
        workflow: "ship".to_string(),
        status: "paused".to_string(),
        step: "review".to_string(),
        past_runs: 0,
    };
    let refusal = world
        .start_with(&mut lifecycle, StartRequest::new(LEAF), Some(reported))
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::ActiveRun);
    assert_eq!(
        refusal.to_string(),
        "This task already has an active workflow: ship, paused at node review. A task runs one \
         workflow at a time. Resume it, or cancel it first."
    );

    assert_eq!(
        text(world.start(&mut lifecycle, StartRequest::new(LEAF))),
        (
            RefusalKind::UnknownWorkflow,
            "No workflow is named 'missing'. Check the name, or create it (workflow: new)."
                .to_string()
        )
    );
    world.leaf_file().todos[1].workflow = Some("broken".to_string());

    let (kind, message) = text(world.start(&mut lifecycle, StartRequest::new(LEAF)));
    assert_eq!(kind, RefusalKind::Invalid);
    assert!(message.starts_with("Workflow 'broken' has "), "{message}");
    assert!(
        message.ends_with("Fix the definition (workflow: validate lists them)."),
        "{message}"
    );
    world.leaf_file().todos[1].workflow = Some("full".to_string());

    assert_eq!(
        text(world.start(&mut lifecycle, StartRequest::new(LEAF))),
        (
            RefusalKind::MissingInput,
            "Workflow 'full' needs the input 'pr' (from task.pr), which has no value. Fill it in \
             on the task, or give it when starting."
                .to_string()
        )
    );
    let mut request = StartRequest::new(LEAF);
    request.overrides.insert(
        "pr".to_string(),
        InputValue::Text("https://example.com/pr/7".to_string()),
    );

    assert_eq!(
        text(world.start(&mut lifecycle, request.clone())),
        (
            RefusalKind::AgentUnavailable,
            "Node 'work' needs Claude Code, which cannot run. Install Claude Code, then log in"
                .to_string()
        )
    );
    world.checks.agent = None;

    assert_eq!(
        text(world.start(&mut lifecycle, request.clone())),
        (
            RefusalKind::InterpreterMissing,
            "Node 'check' needs a program interpreter, which is missing. install Python 3.8+ or \
             set workflows.programs.python"
                .to_string()
        )
    );
    world.checks.interpreter = None;

    let (kind, message) = text(world.start(&mut lifecycle, request.clone()));
    assert_eq!(kind, RefusalKind::McpServerMissing);
    assert!(
        message.starts_with(
            "Node 'work' cannot use an MCP server it allows. github: MCP server not installed \
             for claude"
        ),
        "{message}"
    );
    world.checks.mcp = Some(BTreeSet::from(["github".to_string()]));

    let (kind, message) = text(world.start(&mut lifecycle, request.clone()));
    assert_eq!(kind, RefusalKind::LowDiskSpace);
    assert!(
        message.starts_with("Not enough free space: only 10 MB free"),
        "{message}"
    );
    assert!(
        message.ends_with("Free some space, or lower workflows.min_free_disk_mb."),
        "{message}"
    );
    *world.worktree_error.lock().unwrap() = None;

    assert_eq!(
        text(world.start(&mut lifecycle, request.clone())),
        (
            RefusalKind::NoTaskWorktree,
            "This task has no worktree. Start the task first (task: start).".to_string()
        )
    );
    world.leaf_file().worktree = Some(world.root.join("task-worktree").display().to_string());

    let run = world.start(&mut lifecycle, request).unwrap();
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Queued));
    // Nothing was written for the refused starts: only this run has a record.
    let runs_dir = world.tree.projects[0].task.children[0].dir.join("runs");
    assert_eq!(fs::read_dir(&runs_dir).unwrap().count(), 1);
    let record = lifecycle.record(&run).unwrap();
    assert_eq!(record.workflow, "full");
    assert_eq!(record.todo.as_ref().unwrap().index, 1);
    assert_eq!(record.todo.as_ref().unwrap().name, "implement");
    assert_eq!(record.attempts.len(), 1);
    assert!(runs_dir.join(&run).join("run.toml").is_file());
    assert!(
        definition_copy_dir(&attempt_dir(&runs_dir.join(&run), 1), 0)
            .join(DEFINITION_FILE)
            .is_file()
    );
}

#[test]
fn a_task_worktree_that_is_not_there_refuses_with_git_worktrees() {
    let mut world = World::new();
    world.leaf_file().worktree = None;
    let mut lifecycle = Lifecycle::new(
        FakeRunner::new(),
        Box::new(GitWorktrees::system()),
        world.settings(),
    );
    let refusal = world
        .start_with(&mut lifecycle, StartRequest::new(LEAF), None)
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::NoTaskWorktree);
}

#[test]
fn a_second_start_names_the_workflow_state_and_node_of_the_active_run() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let run = world.start(&mut lifecycle, with_workflow("two")).unwrap();
    settle(&mut lifecycle);
    assert_eq!(started_nodes(&lifecycle), ["plan"]);

    lifecycle.pause(&run).unwrap();
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Pausing));
    // The running node finishes; nothing new starts.
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Paused));
    assert_eq!(started_nodes(&lifecycle), ["plan"]);

    let refusal = world
        .start(&mut lifecycle, with_workflow("single"))
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::ActiveRun);
    assert_eq!(
        refusal.to_string(),
        "This task already has an active workflow: two, paused at node plan. A task runs one \
         workflow at a time. Resume it, or cancel it first."
    );
    assert_eq!(
        refusal.offers,
        vec![Offer::Resume(run.clone()), Offer::Cancel(run.clone())]
    );

    // Resume starts what pause held back.
    lifecycle.resume(&run).unwrap();
    settle(&mut lifecycle);
    assert_eq!(started_nodes(&lifecycle), ["plan", "work"]);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Succeeded));
}

#[test]
fn restart_of_a_cancelled_run_is_refused_while_another_run_holds_the_task() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let first = world
        .start(&mut lifecycle, with_workflow("single"))
        .unwrap();
    settle(&mut lifecycle);
    lifecycle.cancel(&first).unwrap();
    let second = world
        .start(&mut lifecycle, with_workflow("single"))
        .unwrap();
    let refusal = lifecycle.restart(&first, &world.dirs, None).unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::ActiveRun);
    assert_eq!(
        refusal.offers,
        vec![Offer::Resume(second.clone()), Offer::Cancel(second)]
    );
    assert_eq!(lifecycle.status(&first), Some(RunStatus::Cancelled));
}

#[gpui::test]
fn a_second_start_is_refused_through_can_start_run(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        WorkflowsSettings::register(cx);
    });
    let world = World::new();
    let worktrees = DirWorktrees {
        root: world.root.join("runs"),
        error: world.worktree_error.clone(),
    };
    let lifecycle = Lifecycle::new(
        Box::new(FakeRunner::new()) as EngineRunner,
        Box::new(worktrees),
        world.settings(),
    );
    let engine = WorkflowEngine::with_lifecycle(world.dirs.clone(), lifecycle);
    let seen: Rc<RefCell<Vec<WorkflowEvent>>> = Rc::default();
    cx.update(|cx| {
        crate::sources::register(&engine, cx);
        let seen = seen.clone();
        WorkflowEngine::observe(cx, move |event, _| seen.borrow_mut().push(event.clone()));
    });

    let run = cx
        .update(|cx| engine.start_in(StartRequest::new(LEAF), &world.tree, cx))
        .unwrap();
    // The start ticks once, so its first node is already running.
    assert_eq!(
        seen.borrow().as_slice(),
        [
            WorkflowEvent::Changed {
                run: run.clone(),
                task_id: LEAF.to_string(),
                state: RunStatus::Queued,
            },
            WorkflowEvent::Changed {
                run: run.clone(),
                task_id: LEAF.to_string(),
                state: RunStatus::Running,
            }
        ]
    );
    engine.lifecycle().tick();

    // The gate `task: mode` and every other caller ask: the source reports the run.
    let start = cx.update(|cx| LiveModesRegistry::can_start_run(LEAF, cx));
    assert!(!start.allowed);
    assert_eq!(
        start.chip.as_deref(),
        Some("Run in progress: single, running, step work")
    );
    assert!(cx.update(|cx| LiveModesRegistry::can_start_run(GROUP, cx).allowed));

    let refusal = cx
        .update(|cx| engine.start_in(with_workflow("two"), &world.tree, cx))
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::ActiveRun);
    assert_eq!(
        refusal.to_string(),
        "This task already has an active workflow: single, running at node work. A task runs one \
         workflow at a time. Resume it, or cancel it first."
    );

    cx.update(|cx| engine.cancel(&run, cx)).unwrap();
    assert!(cx.update(|cx| LiveModesRegistry::can_start_run(LEAF, cx).allowed));
}

fn build_lane() -> Option<LaneRef> {
    Some(LaneRef {
        id: "build-1".to_string(),
        kind: "build".to_string(),
    })
}

#[test]
fn a_task_run_in_a_lane_tree_works_there_and_keeps_its_run_directory_across_a_reload() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let tree = world.root.join("lane-build-1");
    fs::create_dir_all(&tree).unwrap();
    let request = StartRequest {
        lane: build_lane(),
        started_by: StartedBy::Lane,
        tree: RunTree::Lane {
            path: tree.clone(),
            common_dir: None,
            base: None,
            start: None,
            merge_into: None,
        },
        ..with_workflow("single")
    };
    let run = world.start(&mut lifecycle, request).unwrap();
    let binding = lifecycle.binding(&run).unwrap();
    assert_eq!(binding.worktree.path, tree);
    assert_ne!(binding.worktree.run_dir, tree);
    assert!(!binding.worktree.run_dir.starts_with(&tree));
    let text = fs::read_to_string(lifecycle.run_dir(&run).unwrap().join("run.toml")).unwrap();
    let record = RunToml::parse(&text).unwrap();
    assert_eq!(
        record.tree,
        Some(RunTreeRecord::Lane {
            path: tree,
            run_dir: binding.worktree.run_dir.clone(),
        })
    );

    let mut reloaded = world.lifecycle();
    reloaded.load_runs(&world.tree).unwrap();
    let again = reloaded.binding(&run).unwrap();
    assert_eq!(again.worktree, binding.worktree);
}

#[test]
fn a_lane_tree_with_no_lane_is_a_bad_request() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let request = StartRequest {
        tree: RunTree::Lane {
            path: world.root.join("lane"),
            common_dir: None,
            base: None,
            start: None,
            merge_into: None,
        },
        ..with_workflow("single")
    };
    let refusal = world.start(&mut lifecycle, request).unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::BadRequest, "{refusal}");
    assert!(lifecycle.all_runs().is_empty());
}

#[test]
fn a_lane_tree_with_a_start_or_a_task_run_on_a_snapshot_or_named_repository_is_refused() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    for tree in [
        RunTree::Lane {
            path: world.root.join("lane"),
            common_dir: None,
            base: None,
            start: Some("main".to_string()),
            merge_into: None,
        },
        RunTree::Snapshot {
            path: world.root.join("snapshot"),
        },
        RunTree::Fresh {
            repo: Some(world.root.join("repo")),
            base: None,
            merge_into: None,
        },
    ] {
        let request = StartRequest {
            tree,
            lane: build_lane(),
            ..with_workflow("single")
        };
        let refusal = world.start(&mut lifecycle, request).unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::Unsupported, "{refusal}");
    }
    assert!(lifecycle.all_runs().is_empty());
}

#[test]
fn a_task_start_records_its_reserved_id_parent_lane_and_unattended_choice() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let id = bongos_work_model::new_id();
    let request = StartRequest {
        run_id: Some(id.clone()),
        parent: Some("parent-run".to_string()),
        lane: Some(LaneRef {
            id: "lane-1".to_string(),
            kind: "build".to_string(),
        }),
        unattended: Some(UnattendedChoice {
            value: true,
            source: UnattendedSource::Lane,
        }),
        started_by: StartedBy::Lane,
        ..with_workflow("single")
    };
    let run = world.start(&mut lifecycle, request.clone()).unwrap();
    assert_eq!(run, id);
    let text = fs::read_to_string(lifecycle.run_dir(&run).unwrap().join("run.toml")).unwrap();
    let record = RunToml::parse(&text).unwrap();
    assert_eq!(
        record.subject,
        RunSubject::Task {
            id: LEAF.to_string()
        }
    );
    assert_eq!(record.task_id, LEAF);
    assert_eq!(record.parent.as_deref(), Some("parent-run"));
    assert_eq!(record.lane, request.lane);
    assert_eq!(record.unattended, request.unattended);
    assert_eq!(record.started_by, StartedBy::Lane);
    assert_eq!(record.todo.as_ref().unwrap().name, "implement");

    // The reserved id is taken now, and an id that is no UUID v7 is refused.
    for bad in [id, "not-a-uuid".to_string()] {
        let request = StartRequest {
            run_id: Some(bad),
            ..with_workflow("single")
        };
        let refusal = world.start(&mut lifecycle, request).unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::BadRequest, "{refusal}");
    }
}

#[test]
fn a_definition_commit_the_layers_were_not_read_from_is_refused() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let request = StartRequest {
        definition_commit: Some(bongos_project_repo::CommitId("a".repeat(40))),
        ..with_workflow("single")
    };
    let refusal = world.start(&mut lifecycle, request).unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::BadRequest, "{refusal}");
    assert!(lifecycle.all_runs().is_empty());
}

// While a project's writer moves, no run starts or restarts under its files; elsewhere, and once
// the move ends, they do.
#[test]
fn no_run_starts_or_restarts_under_a_project_whose_writer_moves() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let run = world
        .start(&mut lifecycle, with_workflow("single"))
        .unwrap();
    finish_all(&mut lifecycle);
    let files = world.root.join("work");

    lifecycle.refuse_starts_under(&world.root.join("elsewhere"), true);
    lifecycle.refuse_starts_under(&files, true);
    let refusal = lifecycle.restart(&run, &world.dirs, None).unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::Held);
    let refusal = world
        .start(&mut lifecycle, with_workflow("single"))
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::Held);
    assert_eq!(lifecycle.all_runs(), vec![run.clone()]);

    lifecycle.refuse_starts_under(&files, false);
    let started = world
        .start(&mut lifecycle, with_workflow("single"))
        .unwrap();
    assert_ne!(started, run);
}
