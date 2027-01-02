//! Tests of loading runs from disk: `load_runs`, `load_runs_except`, `load_new_runs` and
//! `observe_runs`, and a run resumed after a load.

use std::fs;

use bongos_work_model::{Kind, TaskFile};
use bongos_workflow_model::layers::DEFINITION_FILE;
use bongos_workflow_model::{Event, NodeKey};
use serde_json::json;

use crate::lifecycle::{RunStatus, attempt_dir};
use crate::lifecycle_tests::{events_of, mid_node, run_dir_of, seed, started_nodes};
use crate::test_world::*;

fn sleeper() -> crate::process::NodeProcess {
    let mut command = std::process::Command::new("sleep");
    command.arg("60");
    crate::process::NodeProcess::spawn(
        command,
        std::process::Stdio::null(),
        std::process::Stdio::null(),
        std::process::Stdio::null(),
    )
    .unwrap()
}

#[test]
fn load_runs_loads_a_gate_a_mid_node_run_and_an_ended_run() {
    let world = World::new();
    let gate = seed(&world, "reviewed", |lifecycle, _| {
        lifecycle
            .runtime_mut()
            .runner_mut()
            .script("work", json!({ "summary": "draft", "verdict": "ship" }));
        settle(lifecycle);
        finish_all(lifecycle);
    });
    let mid = seed(&world, "single", mid_node);
    let ended = seed(&world, "single", |lifecycle, _| {
        settle(lifecycle);
        finish_all(lifecycle);
    });

    let mut lifecycle = world.lifecycle();
    let report = lifecycle.load_runs(&world.tree).unwrap();
    assert_eq!(report.loaded.len(), 3, "{report:?}");
    assert!(report.skipped.is_empty(), "{report:?}");

    let gate_state = lifecycle.state(&gate).unwrap();
    assert_eq!(gate_state.open_gates.len(), 1);
    assert!(gate_state.interrupted.is_empty());
    let mid_state = lifecycle.state(&mid).unwrap();
    assert_eq!(mid_state.interrupted.len(), 1);
    assert!(mid_state.running.is_empty());
    assert_eq!(lifecycle.status(&ended), Some(RunStatus::Succeeded));
    // Each run is bound to its attempt's worktree, and nothing resumed by itself.
    assert!(lifecycle.worktree(&mid).unwrap().path.ends_with("run"));
    assert_eq!(lifecycle.task_of(&mid), Some(LEAF));
    lifecycle.tick();
    assert!(lifecycle.runtime().runner().started.is_empty());
}

#[test]
fn load_runs_kills_a_leftover_process_with_a_matching_start_time() {
    let world = World::new();
    let run = seed(&world, "single", mid_node);
    let mut process = sleeper();
    let record = process.record();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while crate::process::start_time(record.pid).is_none() {
        assert!(std::time::Instant::now() < deadline, "no start time");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let record = process.record();
    let mut log = Event::Created.to_line();
    log.push_str(
        &Event::NodeStarted {
            key: NodeKey::new("work", 1),
            try_number: 1,
            pid: record.pid,
            pid_start_time: record.start_time,
        }
        .to_line(),
    );
    fs::write(events_of(&world, &run), log).unwrap();

    let mut lifecycle = world.lifecycle();
    let report = lifecycle.load_runs(&world.tree).unwrap();
    assert_eq!(
        report.orphans,
        vec![(
            run.clone(),
            vec![(
                NodeKey::new("work", 1),
                crate::process::OrphanOutcome::Killed
            )]
        )]
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !process.has_exited() {
        assert!(std::time::Instant::now() < deadline, "not killed");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(lifecycle.state(&run).unwrap().interrupted.len(), 1);
}

/// A client window must not load the runs of a project another process writes: loading marks a
/// node in flight interrupted in that process's log (and stops its process).
#[test]
fn load_runs_except_leaves_the_runs_under_a_skipped_folder_alone() {
    let world = World::new();
    let run = seed(&world, "single", mid_node);
    let before = fs::read(events_of(&world, &run)).unwrap();

    let mut lifecycle = world.lifecycle();
    let report = lifecycle
        .load_runs_except(&world.tree, &[world.root.join("work/app")])
        .unwrap();
    assert!(report.loaded.is_empty(), "{report:?}");
    assert!(report.orphans.is_empty(), "{report:?}");
    assert!(lifecycle.state(&run).is_none());
    assert_eq!(fs::read(events_of(&world, &run)).unwrap(), before);

    let report = lifecycle
        .load_runs_except(&world.tree, &[world.root.join("elsewhere")])
        .unwrap();
    assert_eq!(report.loaded, vec![run.clone()], "{report:?}");
    assert_eq!(lifecycle.state(&run).unwrap().interrupted.len(), 1);
}

/// A client window shows the runs of a project another process writes, read from their records:
/// the Runs panel rows, the status item and the needs-you list see them, nothing drives them, no
/// command reaches them and none of their files changes; what the host writes later is seen at
/// the next read, and an unchanged run is not read again as a change.
#[test]
fn observe_runs_shows_the_runs_another_process_writes_without_touching_them() {
    let world = World::new();
    let files = world.root.join("work/app");
    let mut host = world.lifecycle();
    host.runtime_mut()
        .runner_mut()
        .script("work", json!({ "summary": "draft", "verdict": "ship" }));
    let run = world.start(&mut host, with_workflow("reviewed")).unwrap();
    settle(&mut host);
    assert_eq!(host.status(&run), Some(RunStatus::Running));
    let record = fs::read(run_dir_of(&world, &run).join("run.toml")).unwrap();
    let log = fs::read(events_of(&world, &run)).unwrap();

    let mut client = world.lifecycle();
    let report = client
        .load_runs_except(&world.tree, std::slice::from_ref(&files))
        .unwrap();
    assert!(report.loaded.is_empty(), "{report:?}");
    assert!(client.shown_runs().is_empty(), "nothing read yet");
    assert!(client.observe_runs(&world.tree, std::slice::from_ref(&files)));
    assert!(client.all_runs().is_empty(), "the client drives no run");
    assert!(client.state(&run).is_none());
    assert!(client.is_observed(&run));
    assert_eq!(client.shown_runs(), vec![run.clone()]);
    assert_eq!(client.shown_active_runs(), vec![run.clone()]);
    let shown = client.shown(&run);
    assert_eq!(shown.as_ref().map(|shown| shown.task_of()), Some(LEAF));
    assert_eq!(shown.as_ref().unwrap().record().workflow, "reviewed");
    assert!(shown.as_ref().unwrap().definition().is_some());
    assert_eq!(
        shown.as_ref().map(|shown| shown.attempt_dir()),
        Some(attempt_dir(&run_dir_of(&world, &run), 1))
    );
    drop(shown);
    let rows = crate::present::runs_panel::RunRow::all_in(&client);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].run, run);
    assert_eq!(rows[0].status, RunStatus::Running);
    assert_eq!(rows[0].nodes, vec!["work".to_string()]);
    assert_eq!(
        crate::present::status_item::Summary::of_in(&client).running,
        vec!["work".to_string()]
    );
    assert!(crate::present::gates::needs_you(&client).is_empty());

    // Nothing drives it here, no command reaches it, and nothing is written for it.
    client.tick();
    assert!(client.runtime().runner().started.is_empty());
    assert!(client.take_events().is_empty());
    assert!(client.cancel(&run).is_err());
    assert!(client.pause(&run).is_err());
    assert_eq!(fs::read(events_of(&world, &run)).unwrap(), log);
    assert_eq!(
        fs::read(run_dir_of(&world, &run).join("run.toml")).unwrap(),
        record
    );
    assert!(
        !client.observe_runs(&world.tree, std::slice::from_ref(&files)),
        "no file changed"
    );

    // The host finishes the step and the run waits at its gate: the next read shows it.
    finish_all(&mut host);
    assert!(client.observe_runs(&world.tree, std::slice::from_ref(&files)));
    assert_eq!(client.shown(&run).unwrap().state().open_gates.len(), 1);
    let needs = crate::present::gates::needs_you(&client);
    assert_eq!(needs.len(), 1, "{needs:?}");
    assert_eq!(needs[0].task_id, LEAF);
    assert_eq!(
        crate::present::status_item::Summary::of_in(&client).needing,
        1
    );
    assert!(client.take_events().is_empty());

    // A cleared run is no longer shown, and neither is any once the project is not another's.
    fs::write(run_dir_of(&world, &run).join("cleared"), "").unwrap();
    assert!(client.observe_runs(&world.tree, std::slice::from_ref(&files)));
    assert!(client.shown_runs().is_empty());
    fs::remove_file(run_dir_of(&world, &run).join("cleared")).unwrap();
    assert!(client.observe_runs(&world.tree, std::slice::from_ref(&files)));
    assert!(client.observe_runs(&world.tree, &[]));
    assert!(client.shown_runs().is_empty());
    assert!(!client.is_observed(&run));
}

/// A run the client takes over (its project's writer came back) is shown once, as its own.
#[test]
fn a_run_loaded_here_is_no_longer_shown_from_its_records() {
    let world = World::new();
    let files = world.root.join("work/app");
    let run = seed(&world, "single", mid_node);
    let mut client = world.lifecycle();
    assert!(client.observe_runs(&world.tree, std::slice::from_ref(&files)));
    assert!(client.is_observed(&run));
    let report = client.load_runs(&world.tree).unwrap();
    assert_eq!(report.loaded, vec![run.clone()], "{report:?}");
    assert!(!client.is_observed(&run));
    assert_eq!(client.shown_runs(), vec![run.clone()]);
    // A later read leaves a run this process drives alone.
    client.observe_runs(&world.tree, std::slice::from_ref(&files));
    assert_eq!(client.shown_runs(), vec![run]);
}

#[test]
fn load_runs_skips_a_cleared_run_and_a_corrupt_record() {
    let world = World::new();
    let cleared = seed(&world, "single", mid_node);
    let corrupt = seed(&world, "single", mid_node);
    let kept = seed(&world, "single", mid_node);
    fs::write(run_dir_of(&world, &cleared).join("cleared"), "").unwrap();
    fs::write(run_dir_of(&world, &corrupt).join("run.toml"), "not = [toml").unwrap();

    let mut lifecycle = world.lifecycle();
    let report = lifecycle.load_runs(&world.tree).unwrap();
    assert_eq!(report.loaded, vec![kept]);
    assert_eq!(report.skipped.len(), 1, "{report:?}");
    assert!(report.skipped[0].0.ends_with(&corrupt));
    assert!(lifecycle.state(&cleared).is_none());
    assert!(lifecycle.state(&corrupt).is_none());
}

#[test]
fn load_runs_skips_a_record_without_an_event_log() {
    let world = World::new();
    let run = seed(&world, "single", mid_node);
    fs::remove_file(events_of(&world, &run)).unwrap();

    let mut lifecycle = world.lifecycle();
    let report = lifecycle.load_runs(&world.tree).unwrap();
    assert!(report.loaded.is_empty());
    assert!(report.skipped[0].1.contains("events.jsonl"), "{report:?}");
    // Nothing was created for it either.
    assert!(!events_of(&world, &run).exists());
}

#[test]
fn load_runs_skips_a_damaged_log_and_loads_the_rest() {
    let world = World::new();
    let damaged = seed(&world, "single", mid_node);
    let good = seed(&world, "single", mid_node);
    fs::write(events_of(&world, &damaged), "not json\n").unwrap();

    let mut lifecycle = world.lifecycle();
    let report = lifecycle.load_runs(&world.tree).unwrap();
    assert_eq!(report.loaded, vec![good]);
    assert_eq!(report.skipped.len(), 1, "{report:?}");
    assert!(report.skipped[0].0.ends_with(&damaged));
    assert!(lifecycle.state(&damaged).is_none());
}

#[test]
#[cfg(unix)]
fn load_runs_skips_a_log_that_cannot_be_opened_and_loads_the_rest() {
    use std::os::unix::fs::PermissionsExt;
    let world = World::new();
    let locked = seed(&world, "single", mid_node);
    let good = seed(&world, "single", mid_node);
    let path = events_of(&world, &locked);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
    // Root ignores the mode and opens it anyway; the check below only holds for others.
    let writable = fs::OpenOptions::new().append(true).open(&path).is_ok();

    let mut lifecycle = world.lifecycle();
    let report = lifecycle.load_runs(&world.tree).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    if writable {
        return;
    }
    assert_eq!(report.loaded, vec![good]);
    assert_eq!(report.skipped.len(), 1, "{report:?}");
    assert!(lifecycle.state(&locked).is_none());
}

#[test]
fn load_runs_skips_a_run_id_repeated_in_another_task_directory() {
    let mut world = World::new();
    let run = seed(&world, "single", mid_node);
    let other = world.root.join("work/app/tasks/other");
    fs::create_dir_all(other.join("runs")).unwrap();
    let copy = other.join("runs").join(&run);
    fs::create_dir_all(&copy).unwrap();
    let source = run_dir_of(&world, &run);
    let mut stack = vec![source.clone()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let target = copy.join(path.strip_prefix(&source).unwrap());
            if path.is_dir() {
                fs::create_dir_all(&target).unwrap();
                stack.push(path);
            } else {
                fs::copy(&path, &target).unwrap();
            }
        }
    }
    let mut file = TaskFile::new("Other", Kind::PrShip);
    file.id = "other".to_string();
    let other_task = task(other, file, Vec::new());
    world.tree.projects[0].task.children.push(other_task);

    let mut lifecycle = world.lifecycle();
    let report = lifecycle.load_runs(&world.tree).unwrap();
    assert_eq!(report.loaded, vec![run.clone()]);
    assert_eq!(report.skipped.len(), 1, "{report:?}");
    assert_eq!(lifecycle.all_runs(), vec![run]);
}

#[test]
fn load_runs_takes_the_revision_from_the_log_not_from_a_stray_directory() {
    let world = World::new();
    let run = seed(&world, "single", mid_node);
    let attempt = attempt_dir(&run_dir_of(&world, &run), 1);
    let copy = attempt.join("definition/1");
    fs::create_dir_all(&copy).unwrap();
    fs::write(copy.join(DEFINITION_FILE), "broken").unwrap();

    let mut lifecycle = world.lifecycle();
    let report = lifecycle.load_runs(&world.tree).unwrap();
    assert_eq!(report.loaded, vec![run.clone()], "{report:?}");
    assert_eq!(lifecycle.state(&run).unwrap().definition_rev, None);
}

#[test]
fn load_runs_with_no_runs_directory_loads_and_writes_nothing() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let report = lifecycle.load_runs(&world.tree).unwrap();
    assert!(report.loaded.is_empty() && report.skipped.is_empty());
    assert!(!world.root.join("work").exists());
    assert!(!world.root.join("runs").exists());
}

#[test]
fn load_runs_twice_is_refused_as_a_duplicate() {
    let world = World::new();
    let run = seed(&world, "single", mid_node);
    let mut lifecycle = world.lifecycle();
    lifecycle.load_runs(&world.tree).unwrap();
    match lifecycle.load_runs(&world.tree) {
        Err(crate::runtime::RuntimeError::Duplicate(id)) => assert_eq!(id, run),
        other => panic!("expected Duplicate, got {other:?}"),
    }
    assert_eq!(lifecycle.all_runs(), vec![run]);
}

#[test]
fn resume_after_load_reruns_only_the_interrupted_key() {
    let world = World::new();
    let run = seed(&world, "two", |lifecycle, _| {
        settle(lifecycle);
        lifecycle.runtime_mut().runner_mut().release_all();
        settle(lifecycle);
        assert_eq!(started_nodes(lifecycle), ["plan", "work"]);
    });

    let mut lifecycle = world.lifecycle();
    lifecycle.load_runs(&world.tree).unwrap();
    assert_eq!(
        lifecycle.state(&run).unwrap().interrupted.keys().next(),
        Some(&NodeKey::new("work", 1))
    );
    settle(&mut lifecycle);
    assert!(started_nodes(&lifecycle).is_empty());
    lifecycle.resume(&run).unwrap();
    settle(&mut lifecycle);
    assert_eq!(started_nodes(&lifecycle), ["work"]);

    // The resumed run finishes, with `plan`'s result kept from before the relaunch.
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Succeeded));
    assert_eq!(started_nodes(&lifecycle), ["work"]);
    let state = lifecycle.state(&run).unwrap();
    assert!(state.interrupted.is_empty());
    assert!(
        state
            .finished
            .iter()
            .any(|finished| finished.key == NodeKey::new("plan", 1) && finished.succeeded())
    );
}

// A take-back loads again only the runs its handover moved: a run another handover moved to
// another process stays there, and a run loaded already is not loaded twice.
#[test]
fn load_new_runs_loads_only_the_named_runs_not_loaded_yet() {
    let world = World::new();
    let ours = seed(&world, "single", mid_node);
    let moved_elsewhere = seed(&world, "single", mid_node);
    let mut lifecycle = world.lifecycle();
    let report = lifecycle
        .load_new_runs(&world.tree, std::slice::from_ref(&ours))
        .unwrap();
    assert_eq!(report.loaded, vec![ours.clone()]);
    assert_eq!(lifecycle.all_runs(), vec![ours.clone()]);

    let report = lifecycle
        .load_new_runs(&world.tree, std::slice::from_ref(&ours))
        .unwrap();
    assert!(report.loaded.is_empty(), "{report:?}");
    assert!(lifecycle.state(&moved_elsewhere).is_none());
}

#[test]
fn load_runs_loads_a_run_whose_log_ends_in_a_torn_terminated_line() {
    let world = World::new();
    let torn = seed(&world, "single", mid_node);
    let path = events_of(&world, &torn);
    let mut text = fs::read_to_string(&path).unwrap();
    text.push_str("{\"event\": \"Nope\"}\n");
    fs::write(&path, text).unwrap();

    let mut lifecycle = world.lifecycle();
    let report = lifecycle.load_runs(&world.tree).unwrap();
    assert_eq!(report.loaded, vec![torn.clone()]);
    assert!(report.skipped.is_empty(), "{report:?}");
    assert!(lifecycle.state(&torn).is_some());
}
