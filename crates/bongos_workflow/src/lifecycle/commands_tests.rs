//! Tests of the run commands: cancel, retry (one of three branches, several failed, fresh with its
//! refusal), revise and approve with a field edit, and the resume command. Runs use the scripted
//! [`FakeRunner`]; no agent runs.

use std::fs;

use bongos_workflow_model::layers::DEFINITION_FILE;
use bongos_workflow_model::{Event, InputValue, LayerDirs, NodeKey};
use serde_json::json;

use crate::lifecycle::{
    Lifecycle, Offer, RefusalKind, RunStatus, StartRequest, attempt_dir, definition_copy_dir,
    hash_dir,
};
use crate::lifecycle_tests::started_nodes;
use crate::runtime::fake::FakeRunner;
use crate::test_world::*;

/// `two` without `plan`: a fresh retry must refuse it once `plan` completed.
const TWO_WITHOUT_PLAN: &str = r#"
schema = 1
name = "two"
start = "work"

[nodes.work]
kind = "agent"
prompt = "work.md"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

#[test]
fn after_cancel_another_workflow_starts() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let first = world.start(&mut lifecycle, with_workflow("two")).unwrap();
    settle(&mut lifecycle);
    assert_eq!(lifecycle.active_run(LEAF).unwrap().workflow, "two");

    lifecycle.cancel(&first).unwrap();
    assert_eq!(lifecycle.status(&first), Some(RunStatus::Cancelled));
    assert_eq!(lifecycle.runtime().runner().stopped.len(), 1);
    assert!(lifecycle.active_run(LEAF).is_none());
    let events = lifecycle.take_events();
    assert!(events.contains(&WorkflowEvent::Changed {
        run: first.clone(),
        task_id: LEAF.to_string(),
        state: RunStatus::Cancelled,
    }));

    let second = world
        .start(&mut lifecycle, with_workflow("single"))
        .unwrap();
    assert_ne!(first, second);
    let active = lifecycle.active_run(LEAF).unwrap();
    assert_eq!(active.workflow, "single");
    assert_eq!(active.past_runs, 1);
    // A cancelled run cannot be cancelled again.
    assert_eq!(
        lifecycle.cancel(&first).unwrap_err().kind,
        RefusalKind::WrongState
    );
}

#[test]
fn cancel_closes_out_a_failed_run() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    lifecycle.runtime_mut().runner_mut().fail("work", 1);
    let run = world
        .start(&mut lifecycle, with_workflow("single"))
        .unwrap();
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Failed));
    // A failed run still holds the task.
    assert_eq!(lifecycle.active_run(LEAF).unwrap().status, "failed");
    lifecycle.cancel(&run).unwrap();
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Cancelled));
    assert!(lifecycle.active_run(LEAF).is_none());
}

#[test]
fn retry_after_one_of_three_branches_failed_reruns_only_that_node() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    lifecycle.runtime_mut().runner_mut().fail("b", 1);
    let run = world.start(&mut lifecycle, with_workflow("fan")).unwrap();
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Failed));
    assert_eq!(started_nodes(&lifecycle), ["split", "a", "b", "c"]);

    lifecycle
        .retry(&run, None, false, &world.dirs, None)
        .unwrap();
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Succeeded));
    // Only b reran; a and c kept their results and the join ran once.
    assert_eq!(
        started_nodes(&lifecycle),
        ["split", "a", "b", "c", "b", "gather"]
    );
}

#[test]
fn retry_with_several_failed_steps_lists_them() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    lifecycle
        .runtime_mut()
        .runner_mut()
        .fail("b", 1)
        .fail("c", 1);
    let run = world.start(&mut lifecycle, with_workflow("fan")).unwrap();
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Failed));

    let refusal = lifecycle
        .retry(&run, None, false, &world.dirs, None)
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::SeveralFailed);
    assert_eq!(
        refusal.to_string(),
        "Several steps failed: b[split=1]#1, c[split=2]#1. Pick the one to retry."
    );
    let c: NodeKey = "c[split=2]#1".parse().unwrap();
    lifecycle
        .retry(&run, Some(c), false, &world.dirs, None)
        .unwrap();
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Failed));
    assert_eq!(started_nodes(&lifecycle).last().unwrap(), "c");
}

#[test]
fn retry_fresh_refuses_a_definition_that_drops_a_completed_node() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    lifecycle.runtime_mut().runner_mut().fail("work", 1);
    let run = world.start(&mut lifecycle, with_workflow("two")).unwrap();
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Failed));

    write_definition(world.profile(), "two", TWO_WITHOUT_PLAN);
    let refusal = lifecycle
        .retry(&run, None, true, &world.dirs, None)
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::FreshDefinition);
    assert_eq!(
        refusal.to_string(),
        "the new definition drops node 'plan', which this run completed; restart instead \
         (workflow: restart)"
    );
    let attempt = attempt_dir(lifecycle.run_dir(&run).unwrap(), 1);
    assert!(!definition_copy_dir(&attempt, 1).exists());
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Failed));

    // A definition that keeps `plan` is copied to `definition/1/` and the run continues on it.
    write_definition(world.profile(), "two", TWO);
    fs::write(
        world.profile().join("two").join("work.md"),
        "Do it better\n",
    )
    .unwrap();
    lifecycle
        .retry(&run, None, true, &world.dirs, None)
        .unwrap();
    assert_eq!(
        fs::read_to_string(definition_copy_dir(&attempt, 1).join("work.md")).unwrap(),
        "Do it better\n"
    );
    let events = lifecycle.runtime().events(&run).unwrap();
    assert!(events.contains(&Event::DefinitionReloaded { rev: 1 }));
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Succeeded));
    assert_eq!(started_nodes(&lifecycle), ["plan", "work", "work"]);
}

/// A world whose project layer holds `two` (or `definition`) with the prompt `prompt`.
fn project_layer(world: &mut World, layer: &str, definition: &str, prompt: &str) {
    let dir = world.root.join(layer);
    write_definition(&dir, "two", definition);
    fs::write(dir.join("two").join("work.md"), prompt).unwrap();
    world.dirs.project = Some(dir);
}

/// A run of `two` whose `plan` completed and whose `work` failed.
fn failed_at_work(world: &World, lifecycle: &mut Lifecycle<FakeRunner>) -> String {
    lifecycle.runtime_mut().runner_mut().fail("work", 1);
    let run = world.start(lifecycle, with_workflow("two")).unwrap();
    settle(lifecycle);
    finish_all(lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Failed));
    run
}

#[test]
fn retry_fresh_at_reruns_the_failed_node_on_the_commits_definition_and_keeps_results() {
    let mut world = World::new();
    project_layer(&mut world, "layer-1", TWO, "version 1\n");
    let mut lifecycle = world.lifecycle();
    let run = failed_at_work(&world, &mut lifecycle);
    assert_eq!(started_nodes(&lifecycle), ["plan", "work"]);

    project_layer(&mut world, "layer-2", TWO, "version 2\n");
    let commit = "2".repeat(40);
    let work: NodeKey = "work#1".parse().unwrap();
    lifecycle
        .retry_fresh_at(&run, work, &world.dirs, Some(commit.clone()))
        .unwrap();

    let attempt = attempt_dir(lifecycle.run_dir(&run).unwrap(), 1);
    assert_eq!(
        fs::read_to_string(definition_copy_dir(&attempt, 1).join("work.md")).unwrap(),
        "version 2\n"
    );
    let record = lifecycle.record(&run).unwrap();
    assert_eq!(
        record.attempts[0].definition_commit.as_deref(),
        Some(commit.as_str())
    );
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Succeeded));
    // `plan`'s result is kept: only `work` ran again.
    assert_eq!(started_nodes(&lifecycle), ["plan", "work", "work"]);
}

#[test]
fn retry_fresh_at_refuses_a_graph_that_drops_a_completed_node_and_offers_a_restart() {
    let mut world = World::new();
    project_layer(&mut world, "layer-1", TWO, "version 1\n");
    let mut lifecycle = world.lifecycle();
    let run = failed_at_work(&world, &mut lifecycle);

    project_layer(&mut world, "layer-2", TWO_WITHOUT_PLAN, "version 2\n");
    let refusal = lifecycle
        .retry_fresh_at(
            &run,
            "work#1".parse().unwrap(),
            &world.dirs,
            Some("2".repeat(40)),
        )
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::FreshDefinition);
    let text = refusal.to_string();
    assert!(text.contains("drops node 'plan'"), "{text}");
    assert!(text.contains("workflow: restart"), "{text}");
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Failed));
    assert_eq!(
        lifecycle.record(&run).unwrap().attempts[0].definition_commit,
        None
    );
}

#[test]
fn retry_fresh_at_refuses_a_run_that_is_not_failed() {
    let mut world = World::new();
    project_layer(&mut world, "layer-1", TWO, "version 1\n");
    let mut lifecycle = world.lifecycle();
    let run = world.start(&mut lifecycle, with_workflow("two")).unwrap();
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Succeeded));

    let refusal = lifecycle
        .retry_fresh_at(
            &run,
            "work#1".parse().unwrap(),
            &world.dirs,
            Some("2".repeat(40)),
        )
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::WrongState);
    assert_eq!(started_nodes(&lifecycle), ["plan", "work"]);
}

#[test]
fn retry_fresh_replaces_a_stray_next_revision_directory() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    lifecycle.runtime_mut().runner_mut().fail("work", 1);
    let run = world.start(&mut lifecycle, with_workflow("two")).unwrap();
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Failed));

    // A crash after the copy and before `DefinitionReloaded` left this behind.
    let attempt = attempt_dir(lifecycle.run_dir(&run).unwrap(), 1);
    let stray = definition_copy_dir(&attempt, 1);
    fs::create_dir_all(&stray).unwrap();
    fs::write(stray.join("leftover.md"), "stale\n").unwrap();

    write_definition(world.profile(), "two", TWO);
    lifecycle
        .retry(&run, None, true, &world.dirs, None)
        .unwrap();
    assert!(!stray.join("leftover.md").exists());
    assert!(stray.join(DEFINITION_FILE).is_file());
    let events = lifecycle.runtime().events(&run).unwrap();
    assert!(events.contains(&Event::DefinitionReloaded { rev: 1 }));
}

#[test]
fn retry_fresh_never_removes_a_referenced_revision_directory() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    lifecycle.runtime_mut().runner_mut().fail("work", 2);
    let run = world.start(&mut lifecycle, with_workflow("two")).unwrap();
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Failed));

    write_definition(world.profile(), "two", TWO);
    fs::write(world.profile().join("two").join("work.md"), "Second\n").unwrap();
    lifecycle
        .retry(&run, None, true, &world.dirs, None)
        .unwrap();
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Failed));

    fs::write(world.profile().join("two").join("work.md"), "Third\n").unwrap();
    lifecycle
        .retry(&run, None, true, &world.dirs, None)
        .unwrap();
    let attempt = attempt_dir(lifecycle.run_dir(&run).unwrap(), 1);
    assert_eq!(
        fs::read_to_string(definition_copy_dir(&attempt, 1).join("work.md")).unwrap(),
        "Second\n"
    );
    assert_eq!(
        fs::read_to_string(definition_copy_dir(&attempt, 2).join("work.md")).unwrap(),
        "Third\n"
    );
}

#[test]
fn revise_reruns_the_node_with_the_comment_and_approve_routes_on() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    lifecycle.runtime_mut().runner_mut().script(
        "work",
        json!({ "summary": "first draft", "verdict": "ship" }),
    );
    let run = world
        .start(&mut lifecycle, with_workflow("reviewed"))
        .unwrap();
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::WaitingOnYou));
    let key = NodeKey::new("work", 1);
    assert_eq!(lifecycle.open_gates(&run), std::slice::from_ref(&key));

    let empty = lifecycle.revise(&run, &key, "  ".to_string()).unwrap_err();
    assert_eq!(empty.kind, RefusalKind::WrongState);
    lifecycle
        .revise(&run, &key, "Use smaller steps".to_string())
        .unwrap();
    let prompt = lifecycle.prompt_for(&run, &key, "Do the work\n");
    assert!(
        prompt.starts_with("Do the work\n\nRevision requested:\nUse smaller steps\n"),
        "{prompt}"
    );
    assert!(prompt.contains("\"summary\": \"first draft\""), "{prompt}");
    settle(&mut lifecycle);
    assert_eq!(started_nodes(&lifecycle), ["work", "work"]);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::WaitingOnYou));
    // Not a revision any more once the gate is approved.
    lifecycle.approve(&run, &key, None).unwrap();
    assert_eq!(
        lifecycle.prompt_for(&run, &key, "Do the work"),
        "Do the work"
    );
    settle(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Succeeded));
    // A gate that is not open refuses.
    assert_eq!(
        lifecycle.approve(&run, &key, None).unwrap_err().kind,
        RefusalKind::NoGate
    );
}

#[test]
fn approve_may_set_one_output_field_checked_against_the_schema() {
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

    let invalid = lifecycle
        .approve(&run, &key, Some(("verdict".to_string(), json!("maybe"))))
        .unwrap_err();
    assert_eq!(invalid.kind, RefusalKind::InvalidEdit);
    assert!(
        invalid
            .to_string()
            .starts_with("The new 'verdict' does not fit the output of 'work': "),
        "{invalid}"
    );
    assert!(
        invalid
            .to_string()
            .ends_with("Give a value of the field's type.")
    );
    let unknown = lifecycle
        .approve(&run, &key, Some(("color".to_string(), json!("red"))))
        .unwrap_err();
    assert_eq!(
        unknown.to_string(),
        "Node 'work' has no output field 'color'. Edit one of: summary, verdict."
    );
    assert_eq!(lifecycle.status(&run), Some(RunStatus::WaitingOnYou));

    lifecycle
        .approve(&run, &key, Some(("verdict".to_string(), json!("ship"))))
        .unwrap();
    let state = lifecycle.state(&run).unwrap();
    assert_eq!(
        state.closed_gates.last().unwrap().edit,
        Some(json!({ "verdict": "ship" }))
    );
    settle(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Succeeded));
}

#[test]
fn copy_resume_command_resumes_the_last_session_in_its_worktree() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let run = world
        .start(&mut lifecycle, with_workflow("single"))
        .unwrap();
    assert_eq!(
        lifecycle.resume_command(&run, None).unwrap_err().kind,
        RefusalKind::NoSession
    );
    let worktree = lifecycle.worktree(&run).unwrap().path.clone();
    let key = NodeKey::new("work", 1);
    lifecycle
        .runtime_mut()
        .runner_mut()
        .session("work", "0b5c2f8e-session");
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(
        lifecycle.resume_command(&run, Some(&key)).unwrap(),
        format!(
            "cd '{}' && claude --resume '0b5c2f8e-session'",
            worktree.display()
        )
    );
}
