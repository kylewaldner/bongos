//! Tests of the run lifecycle: every start refusal in order with its text, pause, halt and resume
//! with a hand edit, a hold on a check without a verdict and its resume, retry (one of three
//! branches, several failed, fresh with its refusal), restart as a new attempt, cancel, revise
//! and approve with a field edit, the resume command, and the `workflows` live-modes source
//! refusing a second run through `can_start_run`. Runs use the scripted [`FakeRunner`]; no agent
//! runs. Worktrees are real git worktrees of a temporary repository where a test needs them, with
//! git isolated from the real configuration.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use bongos_work::registry_engine::{ActiveRun, LiveModesRegistry};
use bongos_work_model::store::{Task, WorkTree};
use bongos_work_model::{Kind, TaskFile, TodoState};
use bongos_workflow_model::definition::AgentKind;
use bongos_workflow_model::layers::DEFINITION_FILE;
use bongos_workflow_model::{Event, InputValue, LayerDirs, NodeKey};
use gpui::TestAppContext;
use serde_json::json;
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::WorkflowsSettings;
use crate::engine::{EngineRunner, WorkflowEngine};
use crate::lifecycle::{
    GitWorktrees, Lifecycle, Offer, RefusalKind, RunStatus, RunTree, RunWorktrees, StartContext,
    StartRequest, WorkflowEvent, attempt_dir, definition_copy_dir, hash_dir, schema_file,
    schema_text,
};
use crate::runtime::fake::FakeRunner;
use crate::worktrees::{Git, RunWorktree, TaskCheckout, WorktreeError};
use bongos_workflow_model::record::{RepoTree, StartedBy};
use bongos_workflow_model::{
    LaneRef, RunSubject, RunToml, RunTreeRecord, UnattendedChoice, UnattendedSource,
};

use crate::test_world::*;

/// A build checked by the shipped checks program, with no route for `no_verdict`.
const CHECKED: &str = r#"
schema = 1
name = "checked"
start = "build"

[nodes.build]
kind = "agent"
prompt = "work.md"
output = { summary = { type = "text" } }
routes = [{ to = "check" }]

[nodes.check]
kind = "program"
use = "checks"
routes = [
  { when = { verdict = "pass" }, to = "done" },
  { when = { verdict = "fail" }, to = "broken" },
]

[ends.done]
kind = "success"

[ends.broken]
kind = "failure"
reason = "checks failed"
"#;

/// A checks result with `verdict`, failing `lint`, and `summary`.
fn check_result(verdict: &str, summary: &str) -> serde_json::Value {
    json!({
        "verdict": verdict,
        "failing": ["lint"],
        "scope": "changed files",
        "evidence": [],
        "summary": summary,
    })
}

/// Starts `checked` with its check giving no verdict, and runs until the run is held on it.
fn held_on_the_check(world: &World, lifecycle: &mut Lifecycle<FakeRunner>) -> String {
    write_definition(world.profile(), "checked", CHECKED);
    lifecycle
        .runtime_mut()
        .runner_mut()
        .script("check", check_result("no_verdict", "the runner crashed"));
    let run = world.start(lifecycle, with_workflow("checked")).unwrap();
    finish_all(lifecycle);
    run
}

pub(crate) fn started_nodes(lifecycle: &Lifecycle<FakeRunner>) -> Vec<String> {
    lifecycle
        .runtime()
        .runner()
        .started
        .iter()
        .map(|(_, key)| key.node.clone())
        .collect()
}

/// A real repository with a task worktree on [`TASK_BRANCH`], git isolated from the real
/// configuration; the world's leaf points at it.
pub(crate) fn real_git(world: &mut World) -> GitWorktrees {
    let home = world.root.join("home");
    fs::create_dir_all(&home).unwrap();
    let git = Git::new("git")
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com");
    let repository = world.root.join("repo");
    fs::create_dir_all(&repository).unwrap();
    let run = |directory: &Path, args: &[&str]| {
        futures::executor::block_on(git.run(directory, args)).unwrap();
    };
    run(&repository, &["init", "-q", "-b", "main"]);
    fs::write(repository.join("README.md"), "readme\n").unwrap();
    run(&repository, &["add", "README.md"]);
    run(&repository, &["commit", "-q", "-m", "initial"]);
    let task_worktree = world.root.join("task-git");
    run(
        &repository,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            TASK_BRANCH,
            &task_worktree.to_string_lossy(),
        ],
    );
    world.leaf_file().worktree = Some(task_worktree.to_string_lossy().into_owned());
    GitWorktrees {
        git,
        free_space: Arc::new(|_| None),
    }
}

#[test]
fn halt_then_resume_reruns_the_node_in_the_same_worktree_with_the_hand_edit() {
    let mut world = World::new();
    let worktrees = real_git(&mut world);
    let mut lifecycle = Lifecycle::new(FakeRunner::new(), Box::new(worktrees), world.settings());
    let run = world
        .start(&mut lifecycle, with_workflow("single"))
        .unwrap();
    settle(&mut lifecycle);
    let key = NodeKey::new("work", 1);
    assert_eq!(
        lifecycle.runtime().in_flight(&run),
        std::slice::from_ref(&key)
    );

    assert_eq!(lifecycle.progressing_runs(), std::slice::from_ref(&run));
    lifecycle.halt(&run).unwrap();
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Halted));
    assert_eq!(lifecycle.active_runs(), std::slice::from_ref(&run));
    assert!(
        lifecycle.progressing_runs().is_empty(),
        "a halted run waits for a person"
    );
    assert_eq!(lifecycle.runtime().runner().stopped, [(run.clone(), key)]);
    let halted = lifecycle.halt_worktrees(&run).unwrap();
    let worktree = lifecycle.worktree(&run).unwrap().path.clone();
    assert_eq!(halted.run, worktree);
    assert!(halted.branches.is_empty());
    assert_eq!(lifecycle.active_run(LEAF).unwrap().step, "work");

    // Kyle fixes a file by hand while the run is halted.
    fs::write(worktree.join("fix.txt"), "by hand\n").unwrap();
    lifecycle.resume(&run).unwrap();
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Running));
    assert_eq!(lifecycle.worktree(&run).unwrap().path, worktree);
    assert_eq!(
        fs::read_to_string(worktree.join("fix.txt")).unwrap(),
        "by hand\n"
    );
    let tries: Vec<u32> = lifecycle
        .runtime()
        .events(&run)
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            Event::NodeStarted { try_number, .. } => Some(*try_number),
            _ => None,
        })
        .collect();
    assert_eq!(tries, [1, 2]);
    // The resumed try is not a retry: with `retries = 0` it still runs and succeeds.
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Succeeded));
    assert_eq!(started_nodes(&lifecycle), ["work", "work"]);
}

#[test]
fn a_check_without_a_verdict_holds_the_run_until_resumed() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let run = held_on_the_check(&world, &mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::WaitingOnYou));
    let state = lifecycle.state(&run).unwrap();
    assert_eq!(
        state.held.keys().collect::<Vec<_>>(),
        [&NodeKey::new("check", 1)]
    );
    assert_eq!(started_nodes(&lifecycle), ["build", "check"]);

    lifecycle
        .runtime_mut()
        .runner_mut()
        .script("check", check_result("pass", "all green"));
    lifecycle.resume(&run).unwrap();
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Running));
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Succeeded));
    assert!(lifecycle.state(&run).unwrap().held.is_empty());
    // Only the held check reran; the build kept its result.
    assert_eq!(started_nodes(&lifecycle), ["build", "check", "check"]);
}

#[gpui::test]
fn the_engine_reports_the_worktree_of_the_active_run(cx: &mut TestAppContext) {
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
    assert_eq!(engine.active_run_worktree(LEAF), None);

    let run = cx
        .update(|cx| engine.start_in(StartRequest::new(LEAF), &world.tree, cx))
        .unwrap();
    engine.lifecycle().tick();

    let path = engine.lifecycle().worktree(&run).unwrap().path.clone();
    assert!(path.exists());
    assert_eq!(engine.active_run_worktree(LEAF), Some((run.clone(), path)));
    assert_eq!(engine.active_run_worktree(GROUP), None);

    cx.update(|cx| engine.cancel(&run, cx)).unwrap();
    assert_eq!(engine.active_run_worktree(LEAF), None);
}

#[path = "completion_tests.rs"]
mod completion_tests;
#[path = "enable_tests.rs"]
mod enable_tests;
#[path = "engine_tests.rs"]
mod engine_tests;
#[path = "env_waits_engine_tests.rs"]
mod env_waits_engine_tests;
#[path = "gates_tests.rs"]
mod gates_tests;
#[path = "outcomes_tests.rs"]
mod outcomes_tests;
#[path = "questions_engine_tests.rs"]
mod questions_engine_tests;
#[path = "run_end_tests.rs"]
mod run_end_tests;
#[path = "start_preflight_tests.rs"]
mod start_preflight_tests;
#[path = "start_refusal_tests.rs"]
mod start_refusal_tests;
#[path = "task_link_tests.rs"]
mod task_link_tests;
#[path = "verify_tests.rs"]
mod verify_tests;
#[path = "wait_arrival_tests.rs"]
mod wait_arrival_tests;

/// Starts `workflow` in a lifecycle of its own, lets `drive` move it, and drops the lifecycle (a
/// quit without the `Interrupted` record). The run's files stay on disk in the world.
pub(crate) fn seed(
    world: &World,
    workflow: &str,
    drive: impl FnOnce(&mut Lifecycle<FakeRunner>, &str),
) -> String {
    let mut lifecycle = world.lifecycle();
    let run = world
        .start(&mut lifecycle, with_workflow(workflow))
        .unwrap();
    drive(&mut lifecycle, &run);
    run
}

pub(crate) fn mid_node(lifecycle: &mut Lifecycle<FakeRunner>, _run: &str) {
    settle(lifecycle);
}

pub(crate) fn run_dir_of(world: &World, run: &str) -> PathBuf {
    world.root.join("work/app/tasks/login/runs").join(run)
}

pub(crate) fn events_of(world: &World, run: &str) -> PathBuf {
    attempt_dir(&run_dir_of(world, run), 1).join("events.jsonl")
}

const NETTED: &str = r#"
schema = 1
name = "netted"
start = "fetch"

[nodes.fetch]
kind = "program"
script = "fetch.py"
permissions = { network = ["example.org"] }
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

#[test]
fn restart_and_fresh_retry_refuse_a_network_entry_when_allow_network_is_off() {
    let world = World::new();
    write_definition(world.profile(), "netted", NETTED);
    fs::write(
        world.profile().join("netted").join("fetch.py"),
        "print('ok')\n",
    )
    .unwrap();
    let mut lifecycle = world.lifecycle();
    lifecycle.runtime_mut().runner_mut().fail("fetch", 1);
    let run = world
        .start(&mut lifecycle, with_workflow("netted"))
        .unwrap();
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Failed));

    // `programs.allow_network = false` now: neither a restart nor a fresh retry may run it.
    let mut settings = world.settings();
    settings.programs.allow_network = false;
    lifecycle.set_settings(settings);
    let refusal = lifecycle.restart(&run, &world.dirs, None).unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::Invalid, "{refusal}");
    assert!(refusal.to_string().contains("allow_network"), "{refusal}");
    let refusal = lifecycle
        .retry(&run, None, true, &world.dirs, None)
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::Invalid, "{refusal}");
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Failed));
    assert_eq!(lifecycle.record(&run).unwrap().attempts.len(), 1);
}

#[test]
fn quit_stops_in_flight_work_and_records_interrupted() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let run = world
        .start(&mut lifecycle, with_workflow("single"))
        .unwrap();
    settle(&mut lifecycle);
    assert_eq!(started_nodes(&lifecycle), ["work"]);

    lifecycle.quit();
    let events = lifecycle.runtime().events(&run).unwrap();
    assert!(
        events.iter().any(|event| matches!(
            event,
            Event::Interrupted { keys } if keys == &[NodeKey::new("work", 1)]
        )),
        "{events:?}"
    );
    assert!(!lifecycle.tick(), "nothing starts after a quit");
}

fn seed_succeeded(world: &World) -> String {
    seed(world, "single", |lifecycle, _| {
        settle(lifecycle);
        finish_all(lifecycle);
    })
}

fn seed_cancelled(world: &World) -> String {
    seed(world, "single", |lifecycle, run| {
        settle(lifecycle);
        lifecycle.cancel(run).unwrap();
    })
}

fn seed_failed(world: &World) -> String {
    let mut lifecycle = world.lifecycle();
    lifecycle.runtime_mut().runner_mut().fail("work", 1);
    let run = world
        .start(&mut lifecycle, with_workflow("single"))
        .unwrap();
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    run
}

fn sorted(mut runs: Vec<String>) -> Vec<String> {
    runs.sort();
    runs
}

#[test]
fn clear_finished_hides_succeeded_and_cancelled_runs_and_survives_a_reload() {
    let world = World::new();
    let succeeded = seed_succeeded(&world);
    let cancelled = seed_cancelled(&world);
    let failed = seed_failed(&world);
    let active = seed(&world, "single", mid_node);
    let mut lifecycle = world.lifecycle();
    let report = lifecycle.load_runs(&world.tree).unwrap();
    assert_eq!(report.loaded.len(), 4, "{report:?}");
    assert_eq!(lifecycle.status(&failed), Some(RunStatus::Failed));

    let outcome = lifecycle.clear_finished();
    assert_eq!(
        sorted(outcome.cleared.clone()),
        sorted(vec![succeeded.clone(), cancelled.clone()])
    );
    assert!(outcome.failed.is_empty());
    assert_eq!(
        sorted(lifecycle.all_runs()),
        sorted(vec![failed.clone(), active.clone()])
    );
    assert!(lifecycle.state(&succeeded).is_none());
    assert!(lifecycle.state(&cancelled).is_none());
    for run in [&succeeded, &cancelled] {
        assert!(run_dir_of(&world, run).join("cleared").is_file());
    }
    for run in [&failed, &active] {
        assert!(!run_dir_of(&world, run).join("cleared").exists());
    }

    // Twice is a no-op.
    assert_eq!(lifecycle.clear_finished(), Default::default());

    // A relaunch does not bring them back.
    let mut fresh = world.lifecycle();
    let report = fresh.load_runs(&world.tree).unwrap();
    assert!(report.skipped.is_empty(), "{report:?}");
    assert_eq!(sorted(report.loaded), sorted(vec![failed, active]));
}

#[test]
fn clear_finished_with_nothing_to_clear_writes_nothing() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    assert_eq!(lifecycle.clear_finished(), Default::default());
    assert!(!world.root.join("work/app/tasks/login/runs").exists());

    let active = seed(&world, "single", mid_node);
    let mut lifecycle = world.lifecycle();
    lifecycle.load_runs(&world.tree).unwrap();
    assert_eq!(lifecycle.clear_finished(), Default::default());
    assert!(!run_dir_of(&world, &active).join("cleared").exists());
    assert_eq!(lifecycle.all_runs(), vec![active]);
}

#[test]
fn a_failed_marker_write_leaves_the_run_listed() {
    let world = World::new();
    let blocked = seed_succeeded(&world);
    let fine = seed_cancelled(&world);
    let mut lifecycle = world.lifecycle();
    lifecycle.load_runs(&world.tree).unwrap();
    // A directory where the marker goes: the write fails.
    fs::create_dir(run_dir_of(&world, &blocked).join("cleared")).unwrap();

    let outcome = lifecycle.clear_finished();
    assert_eq!(outcome.cleared, vec![fine.clone()]);
    assert_eq!(outcome.failed.len(), 1);
    assert_eq!(outcome.failed[0].0, blocked);
    assert_eq!(lifecycle.status(&blocked), Some(RunStatus::Succeeded));
    assert!(lifecycle.state(&fine).is_none());
}

#[test]
fn find_cleared_lists_the_finished_cleared_runs_with_their_worktrees() {
    let world = World::new();
    let succeeded = seed_succeeded(&world);
    let active = seed(&world, "single", mid_node);
    // Nothing is cleared yet.
    assert!(crate::lifecycle::find_cleared(&world.tree).is_empty());

    let mut lifecycle = world.lifecycle();
    lifecycle.load_runs(&world.tree).unwrap();
    let worktree = lifecycle.worktree(&succeeded).unwrap().clone();
    assert_eq!(lifecycle.clear_finished().cleared, vec![succeeded.clone()]);
    // A marker on a run that is not finished never offers its worktree.
    fs::write(run_dir_of(&world, &active).join("cleared"), "").unwrap();

    let found = crate::lifecycle::find_cleared(&world.tree);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].id, succeeded);
    assert_eq!(found[0].status, RunStatus::Succeeded);
    assert_eq!(found[0].worktree, worktree);
    assert_eq!(found[0].dir, run_dir_of(&world, &succeeded));
    assert_eq!(
        found[0].finished,
        fs::metadata(events_of(&world, &succeeded))
            .unwrap()
            .modified()
            .unwrap()
    );
}

#[test]
fn the_engine_dump_names_each_run_with_its_state_and_work_in_flight() {
    let world = World::new();
    let ended = seed_succeeded(&world);
    let mut lifecycle = world.lifecycle();
    lifecycle.load_runs(&world.tree).unwrap();
    let mut settings = world.settings();
    settings.limits.run_max_cost_usd = Some(5.0);
    lifecycle.set_settings(settings);
    let running = world
        .start(&mut lifecycle, with_workflow("single"))
        .unwrap();

    // Started, not yet ticked: queued first.
    let text = lifecycle.dump_text();
    assert!(text.contains("runs: 2"), "{text}");
    assert!(
        text.contains(&format!(
            "run {running} task {LEAF} workflow single: queued;"
        )),
        "{text}"
    );
    assert!(text.contains("queue position 1"), "{text}");
    assert!(
        text.contains(&format!(
            "run {ended} task {LEAF} workflow single: succeeded;"
        )),
        "{text}"
    );
    assert!(text.contains("tries in flight: none"), "{text}");

    settle(&mut lifecycle);
    let text = lifecycle.dump_text();
    assert!(
        text.contains(&format!("run {running} task {LEAF} workflow single: running; in flight: work#1; not queued; cost $0.00, cap $5.00")),
        "{text}"
    );
    assert!(text.contains("agent (claude): 1"), "{text}");
}

#[test]
fn an_edited_gate_field_is_what_the_next_node_state_holds() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    lifecycle
        .runtime_mut()
        .runner_mut()
        .script("work", json!({ "summary": "done", "verdict": "hold" }));
    let run = world
        .start(&mut lifecycle, with_workflow("reviewed"))
        .unwrap();
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    let key = NodeKey::new("work", 1);

    let fields = lifecycle.gate_fields(&run, &key);
    let named: Vec<(&str, &serde_json::Value)> = fields
        .iter()
        .map(|field| (field.name.as_str(), &field.value))
        .collect();
    assert_eq!(
        named,
        vec![("summary", &json!("done")), ("verdict", &json!("hold"))]
    );

    lifecycle
        .approve(&run, &key, Some(("verdict".to_string(), json!("ship"))))
        .unwrap();
    let state = lifecycle.state(&run).unwrap();
    let doc = bongos_workflow_model::state_doc::build(
        &[],
        &state,
        bongos_workflow_model::state_doc::RunIdentity {
            id: run.clone(),
            workflow: "reviewed".to_string(),
            todo: Some(bongos_workflow_model::record::TodoRef {
                index: 1,
                name: "implement".to_string(),
            }),
            task_id: LEAF.to_string(),
            task_dir: world.root.clone(),
            branch: TASK_BRANCH.to_string(),
            run_branch: "run".to_string(),
        },
        &toml::Table::new(),
        bongos_workflow_model::state_doc::Paths {
            worktree: world.root.clone(),
            scratch: world.root.clone(),
            trees: Default::default(),
            files_dir: None,
        },
    );
    let value: serde_json::Value = serde_json::from_str(&doc.to_json()).unwrap();
    assert_eq!(
        value["results"]["work"],
        json!({ "summary": "done", "verdict": "ship" })
    );
}

/// `two` whose `work` also takes an optional `note`.
const TWO_WITH_NOTE: &str = r#"
schema = 1
name = "two"
start = "plan"

[nodes.plan]
kind = "agent"
prompt = "work.md"
output = { summary = { type = "text" } }
routes = [{ to = "work" }]

[nodes.work]
kind = "agent"
prompt = "work.md"
output = { summary = { type = "text" }, note = { type = "text", optional = true } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// `plan` takes its schema from `schemas/report.json`, a user's file in the definition directory.
const FILE_SCHEMA: &str = r#"
schema = 1
name = "report"
start = "plan"

[nodes.plan]
kind = "agent"
prompt = "work.md"
output_schema = "schemas/report.json"
routes = [{ to = "work" }]

[nodes.work]
kind = "agent"
prompt = "work.md"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

fn report_schema(count_type: &str) -> String {
    format!(
        r#"{{"type":"object","required":["report"],"properties":{{"report":{{"type":"object","properties":{{"n":{{"type":"{count_type}"}}}}}}}}}}"#
    )
}

fn write_report_schema(profile: &Path, text: &str) {
    let dir = profile.join("report").join("schemas");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("report.json"), text).unwrap();
}

/// A world whose `report` workflow reads `schemas/report.json`, with `plan` finished and `work`
/// failed once, so a fresh retry is possible.
fn failed_after_a_file_schema_plan(world: &World, lifecycle: &mut Lifecycle<FakeRunner>) -> String {
    write_definition(world.profile(), "report", FILE_SCHEMA);
    write_report_schema(world.profile(), &report_schema("number"));
    lifecycle
        .runtime_mut()
        .runner_mut()
        .script("plan", json!({ "report": { "n": 1 } }))
        .fail("work", 1);
    let run = world.start(lifecycle, with_workflow("report")).unwrap();
    settle(lifecycle);
    finish_all(lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Failed));
    run
}

#[test]
fn each_revision_writes_every_nodes_document_beside_the_definition_copy() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    lifecycle.runtime_mut().runner_mut().fail("work", 1);
    let run = world.start(&mut lifecycle, with_workflow("two")).unwrap();
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    let attempt = attempt_dir(lifecycle.run_dir(&run).unwrap(), 1);
    let definition = lifecycle.runtime().definition(&run).unwrap().clone();
    let first = schema_file(&attempt, 0, "work");
    assert!(!first.starts_with(definition_copy_dir(&attempt, 0)));
    assert_eq!(
        fs::read_to_string(&first).unwrap(),
        definition
            .node("work")
            .unwrap()
            .schema
            .document()
            .to_string()
    );

    // A relaunch reads the revision's file instead of writing it again.
    let node = definition.node("work").unwrap();
    fs::write(&first, "{\"title\":\"kept\"}").unwrap();
    assert_eq!(
        schema_text(&attempt, 0, node).unwrap(),
        "{\"title\":\"kept\"}"
    );
    fs::remove_file(&first).unwrap();
    assert_eq!(
        schema_text(&attempt, 0, node).unwrap(),
        node.schema.document().to_string()
    );
    assert!(first.is_file());

    // A fresh retry writes the next revision's file and leaves revision 0 alone.
    write_definition(world.profile(), "two", TWO);
    lifecycle
        .retry(&run, None, true, &world.dirs, None)
        .unwrap();
    assert!(schema_file(&attempt, 1, "plan").is_file());
    assert!(schema_file(&attempt, 1, "work").is_file());
    assert!(first.is_file());
}

#[test]
fn a_fresh_retry_with_a_changed_output_validates_against_the_new_document() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    lifecycle
        .runtime_mut()
        .runner_mut()
        .script("work", json!({ "summary": "s", "note": "n" }))
        .fail("work", 1);
    let run = world.start(&mut lifecycle, with_workflow("two")).unwrap();
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Failed));

    write_definition(world.profile(), "two", TWO_WITH_NOTE);
    lifecycle
        .retry(&run, None, true, &world.dirs, None)
        .unwrap();
    let attempt = attempt_dir(lifecycle.run_dir(&run).unwrap(), 1);
    let old = fs::read_to_string(schema_file(&attempt, 0, "work")).unwrap();
    let new = fs::read_to_string(schema_file(&attempt, 1, "work")).unwrap();
    assert_ne!(old, new);
    assert!(new.contains("\"note\""), "{new}");
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    // `note` is not in revision 0's document, so only the new one accepts the result.
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Succeeded));
}

#[test]
fn a_users_schema_file_is_untouched_and_the_definition_hash_unchanged() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    // The user's own file is named like the node it belongs to.
    write_definition(
        world.profile(),
        "named",
        &FILE_SCHEMA
            .replace("schemas/report.json", "schemas/plan.json")
            .replace("name = \"report\"", "name = \"named\""),
    );
    let own = report_schema("number");
    let named = world.profile().join("named").join("schemas");
    fs::create_dir_all(&named).unwrap();
    fs::write(named.join("plan.json"), &own).unwrap();
    let run = world.start(&mut lifecycle, with_workflow("named")).unwrap();
    let attempt = attempt_dir(lifecycle.run_dir(&run).unwrap(), 1);
    let copy = definition_copy_dir(&attempt, 0);
    assert_eq!(
        fs::read_to_string(copy.join("schemas/plan.json")).unwrap(),
        own
    );
    // The engine's file is the node's document, in its own directory.
    let written = fs::read_to_string(schema_file(&attempt, 0, "plan")).unwrap();
    assert!(written.contains("\"report\""), "{written}");
    assert!(!copy.join("schemas").join("0").exists());
    let record = lifecycle.record(&run).unwrap();
    assert_eq!(record.attempts[0].definition_hash, hash_dir(&copy));
}

#[test]
fn a_file_schemas_data_field_reaches_the_recorded_result() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let run = failed_after_a_file_schema_plan(&world, &mut lifecycle);
    let state = lifecycle.state(&run).unwrap();
    let plan = state.last_finish(&NodeKey::new("plan", 1)).unwrap();
    assert_eq!(plan.result, Some(json!({ "report": { "n": 1 } })));
}

#[test]
fn a_fresh_retry_changing_a_nested_property_of_a_data_field_is_refused() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let run = failed_after_a_file_schema_plan(&world, &mut lifecycle);

    write_report_schema(world.profile(), &report_schema("string"));
    let refusal = lifecycle
        .retry(&run, None, true, &world.dirs, None)
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::FreshDefinition);
    assert!(
        refusal
            .to_string()
            .contains("changes output field 'report' of 'plan'"),
        "{refusal}"
    );
    let attempt = attempt_dir(lifecycle.run_dir(&run).unwrap(), 1);
    assert!(!schema_file(&attempt, 1, "plan").exists());

    // The same subschema passes, whatever else the definition changes.
    write_report_schema(world.profile(), &report_schema("number"));
    fs::write(world.profile().join("report").join("work.md"), "Again\n").unwrap();
    lifecycle
        .retry(&run, None, true, &world.dirs, None)
        .unwrap();
    assert!(schema_file(&attempt, 1, "plan").is_file());
}

#[path = "group_run_tests.rs"]
mod group_run_tests;

#[path = "landing_tests.rs"]
mod landing_tests;

#[path = "project_run_tests.rs"]
mod project_run_tests;

#[path = "start_overrides_tests.rs"]
mod start_overrides_tests;

#[path = "workflow_tests_tests.rs"]
mod workflow_tests_tests;

pub(crate) fn project_request(workflow: &str) -> StartRequest {
    StartRequest {
        workflow: Some(workflow.to_string()),
        ..StartRequest::project(GROUP)
    }
}

#[test]
fn attempts_record_the_version_of_the_process_that_created_them() {
    let mut world = World::new();
    let worktrees = real_git(&mut world);
    let mut lifecycle = Lifecycle::new(FakeRunner::new(), Box::new(worktrees), world.settings());
    lifecycle.set_bongos_version("1.2.3");
    lifecycle.runtime_mut().runner_mut().fail("work", 1);
    let run = world.start(&mut lifecycle, with_workflow("two")).unwrap();
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Failed));
    let first = lifecycle.record(&run).unwrap().attempts[0].clone();
    assert_eq!(first.bongos_version.as_deref(), Some("1.2.3"));

    lifecycle.set_bongos_version("4.5.6");
    lifecycle.restart(&run, &world.dirs, None).unwrap();
    let attempts = &lifecycle.record(&run).unwrap().attempts;
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].bongos_version.as_deref(), Some("1.2.3"));
    assert_eq!(attempts[1].bongos_version.as_deref(), Some("4.5.6"));
}
