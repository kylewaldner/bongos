use bongos_lanes_model::{Author, LaneId, LaneState, TaskId};
use bongos_project_repo::{Location, StateStore};
use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::dispatcher::{DispatcherRecord, put_dispatcher};
use crate::dispatcher_tests::hold_seam_tests::{HELD, HoldExtension, fix_reason};
use crate::lane_control::{DispatcherPhase, RunEnd};
use crate::store::write_state;
use crate::test_support::{lanes_state, writer};

fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(ToString::to_string).collect()
}

#[test]
fn the_arguments_are_json_and_a_lane() {
    assert_eq!(parse_args(&[]).unwrap(), ReadArgs::default());
    let parsed = parse_args(&args(&["--json", "--lane", "build-2"])).unwrap();
    assert!(parsed.json);
    assert_eq!(parsed.lane, Some(LaneId::new("build", 2)));
    for bad in [&["--lane"][..], &["--lane", "nolane"], &["--bogus"]] {
        assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn a_reader_shows_the_lanes_the_writer_recorded() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    writer
        .transact(|tx| write_state(tx, &lanes_state()))
        .unwrap();
    let folder = root.path().join("project");
    let location = Location {
        id: "project-1".to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state: folder.join("state"),
        folder,
        remote: None,
        converted_from: None,
    };
    let reader = StateStore::open_reader(&location).unwrap();

    let status = reader.read(status_from_read).unwrap();
    assert_eq!(status.phase, None);
    let ids: Vec<String> = status
        .lanes
        .iter()
        .map(|lane| lane.id.to_string())
        .collect();
    assert_eq!(ids, ["build-1", "docs-1"]);
    let build = &status.lanes[0];
    assert_eq!(build.state, LaneState::Running);
    assert_eq!(build.task, Some(TaskId::new("feature")));
    assert_eq!(build.jobs_done, 2);

    writer
        .transact(|tx| {
            put_dispatcher(
                tx,
                &DispatcherRecord {
                    run_id: "run-1".to_string(),
                    host: "host-1".to_string(),
                    started: "2026-03-01T10:00:00Z".to_string(),
                    by: Author::System,
                    bound: None,
                    unattended: None,
                    definition_commit: None,
                    table_commit: Some("abc".to_string()),
                    table_wait: None,
                    stopped_by: None,
                    ended: Some(RunEnd::Cancelled),
                },
            )
        })
        .unwrap();
    let status = reader.read(status_from_read).unwrap();
    assert_eq!(
        status.phase,
        Some(DispatcherPhase::Ended(RunEnd::Cancelled))
    );
    assert_eq!(status.table_commit.as_deref(), Some("abc"));
}

#[test]
fn the_status_text_names_each_lane_and_a_split_master() {
    let doc = json!({
        "header": {
            "dispatcher": "running", "lanes": 2, "running": 1, "idle": 1, "waiting": 0,
            "paused": 0, "stopped": 0, "halted": 0,
        },
        "master_split": { "change_id": "c1" },
        "lanes": [
            { "id": "build-1", "state": "running", "task": "t1", "goal": "Ship", "run": "r1",
              "workflow": "build", "run_lifecycle": "running", "reason": null, "jobs_done": 3 },
            { "id": "build-2", "state": "idle", "task": null, "jobs_done": 0 },
        ],
    });
    let text = status_text(&doc);
    assert!(text.starts_with("lanes: 2 (dispatcher running): 1 running, 1 idle"));
    assert!(text.contains("master is split"));
    assert!(text.contains("build-1  running  t1 (Ship)  run r1 of build (running)  3 jobs done"));
    assert!(text.contains("build-2  idle  0 jobs done"));
}

#[test]
fn the_status_text_names_each_waiting_fix_after_the_lanes() {
    let mut doc = json!({
        "header": {
            "dispatcher": "running", "lanes": 1, "running": 0, "idle": 1, "waiting": 0,
            "paused": 0, "stopped": 0, "halted": 0,
        },
        "lanes": [{ "id": "build-1", "state": "idle", "task": null, "jobs_done": 0 }],
    });
    let plain = status_text(&doc);
    assert!(!plain.contains("fix "));
    doc["fix_waits"] =
        json!(["fixes#3 waits: waits for task group Invoice export (area billing)"]);
    let text = status_text(&doc);
    assert_eq!(
        text,
        format!(
            "{plain}\nfix fixes#3 waits: waits for task group Invoice export (area billing)"
        )
    );
}

#[test]
fn the_status_text_says_what_a_waiting_run_waits_on_the_environment_for() {
    use bongos_workflow::lifecycle::RunStatus;
    use bongos_workflow_model::record::{EnvWait, WaitAction};
    use bongos_workflow_model::{Event, Failure, FailureReason, NodeKey, replay};

    let key = NodeKey::new("build", 1);
    let failure = Failure::new(FailureReason::DiskBelowFloor, Some(key.clone()), "2% free");
    let state = replay(&[
        Event::Created,
        Event::NodeStarted {
            key: key.clone(),
            try_number: 1,
            pid: 0,
            pid_start_time: 0,
        },
        Event::NodeFinished {
            key: key.clone(),
            try_number: 1,
            result: None,
            failure: Some(failure.clone()),
            cost_usd: 0.0,
            turns: None,
            elapsed_ms: 0,
            session_id: None,
            confinement_refusals: Vec::new(),
            tokens: None,
            stop: Default::default(),
        },
        Event::EnvWaitStarted {
            key: Some(key),
            wait: EnvWait::for_failure(&failure, WaitAction::Wait, "2026-01-01T00:00:00Z"),
        },
    ]);
    let line = crate::lanes_rows::run_lifecycle_line(RunStatus::of(&state), Some(&state));
    assert_eq!(
        line,
        "running: Waiting on environment: disk below floor, build: 2% free"
    );
    assert_eq!(
        crate::lanes_rows::run_lifecycle_line(RunStatus::Running, None),
        "running"
    );
    let doc = json!({
        "header": { "dispatcher": "running", "lanes": 1, "running": 1 },
        "lanes": [
            { "id": "build-1", "state": "running", "task": "t1", "run": "r1",
              "workflow": "build", "run_lifecycle": line, "jobs_done": 0 },
        ],
    });
    assert!(status_text(&doc).contains(
        "run r1 of build (running: Waiting on environment: disk below floor, build: 2% free)"
    ));
}

// A lane waiting on its environment keeps a plain text `reason` in the `lanes-status 1`
// document, which the existing status reader shows as before.
#[test]
fn an_environment_wait_stays_a_text_reason_in_the_status_document() {
    use crate::lane_control::LaneStatus;
    use crate::status_doc::{StatusFacts, status_doc};
    use bongos_lanes_model::WaitReason;

    let reason = "/mnt/fast is not mounted";
    let status = crate::lane_control::LanesStatus {
        phase: Some(DispatcherPhase::Running),
        table_commit: None,
        table_wait: None,
        lanes: vec![LaneStatus {
            id: LaneId::new("build", 1),
            state: LaneState::Waiting,
            reason: Some(WaitReason::Environment(reason.to_string())),
            task: Some(TaskId::new("t1")),
            pause_requested: false,
            stop_requested: false,
            asked: None,
            job: None,
            jobs_done: 0,
            runs_on: None,
        }],
    };
    let facts = StatusFacts {
        project: "p1",
        split: None,
        goal: &|_| None,
        run_lifecycle: &|_| None,
        waits_on_landing: &|_| false,
    };
    let doc = status_doc(&status, &facts);
    let parsed: Value = serde_json::from_str(&doc.to_string()).unwrap();
    assert_eq!(parsed["schema"], "lanes-status 1");
    assert_eq!(parsed["lanes"][0]["reason"].as_str(), Some(reason));
    let text = status_text(&parsed);
    assert!(text.contains("1 waiting"), "{text}");
    assert!(text.contains(reason), "{text}");
}

/// The picker's inputs over `tasks` (all top-level) with one build lane.
fn loaded(tasks: Vec<bongos_lanes_model::PickTask>) -> Loaded {
    let top = tasks.iter().map(|task| task.id.clone()).collect();
    Loaded {
        graph: bongos_lanes_model::PickGraph::new(top, tasks),
        table: parse(&format!(
            "schema = 1\n{}",
            crate::dispatcher_tests::builds(1)
        ))
        .unwrap(),
        options: PickOptions::default(),
    }
}

#[test]
fn a_pick_answers_for_one_lane_and_skips_a_task_with_an_active_run() {
    let mut busy = crate::dispatcher_tests::leaf("a");
    busy.active_run = Some("01890a5d-ac96-774b-bcce-b302099a8057".to_string());
    let free = crate::dispatcher_tests::leaf("b");
    let lane = LaneId::new("build", 1);
    let state = LanesState::default();

    let (text, doc) = pick_answer(
        Pick::One,
        Some(&lane),
        &loaded(vec![busy.clone(), free]),
        &state,
    )
    .unwrap();
    assert!(text.starts_with("build-1: would start b with w"), "{text}");
    assert_eq!(doc["lane"], "build-1");
    assert!(doc["outcome"].is_object(), "{doc}");

    let (text, _) = pick_answer(Pick::One, Some(&lane), &loaded(vec![busy]), &state).unwrap();
    assert!(
        text.starts_with("build-1: nothing to do (a waits: "),
        "{text}"
    );
    assert!(text.contains("is active"), "{text}");

    assert!(pick_answer(Pick::One, None, &loaded(Vec::new()), &state).is_err());
    let (text, doc) = pick_answer(Pick::DryRun, None, &loaded(Vec::new()), &state).unwrap();
    assert!(text.starts_with("build-1: nothing to do"), "{text}");
    assert!(doc.get("per_lane").is_some(), "{doc}");
}

/// The options a dry run with no dispatcher and no run engine here picks with over `read`.
fn options_over(loaded: &Loaded, read: &PickRead) -> PickOptions {
    current_options(
        &OptionSources {
            dispatcher: None,
            engine: None,
            profile: None,
            project: "project-1",
            scope: &crate::EngineScope::default(),
        },
        loaded,
        read,
    )
}

/// What the dry run reads over `writer`'s store with `extension` registered.
fn read_with(
    writer: &bongos_project_repo::StateWriter,
    extension: &Arc<HoldExtension>,
    loaded: &Loaded,
) -> PickRead {
    let extensions: Vec<Arc<dyn PickExtension>> = vec![extension.clone()];
    writer
        .read(|read| read_pick_state_with(read, &extensions, "project-1", &loaded.graph))
        .unwrap()
}

// First use: an extension that holds nothing leaves the options as they were with none.
#[test]
fn an_extension_holding_nothing_leaves_the_options_as_with_none() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let loaded = loaded(vec![crate::dispatcher_tests::leaf("a")]);
    let plain = writer.read(read_pick_state).unwrap();
    assert_eq!(plain.holds, Holds::default());
    let read = read_with(&writer, &Arc::new(HoldExtension::default()), &loaded);
    assert_eq!(read.holds, Holds::default());
    assert_eq!(options_over(&loaded, &read), options_over(&loaded, &plain));
}

#[test]
fn a_dry_run_shows_the_hold_of_an_extension_as_the_lanes_wait() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    writer
        .transact(|tx| tx.kv(HELD).put("a", toml::Value::Boolean(true)))
        .unwrap();
    let mut loaded = loaded(vec![crate::dispatcher_tests::leaf("a")]);
    let read = read_with(&writer, &Arc::new(HoldExtension::default()), &loaded);
    loaded.options = options_over(&loaded, &read);
    assert_eq!(
        loaded.options.holds.get(&TaskId::new("a")),
        Some(&fix_reason())
    );

    let (text, _) = pick_read_answer(Pick::DryRun, None, &loaded, &read).unwrap();
    assert!(
        text.contains(&format!(
            "build-1: nothing to do (a waits: {})",
            fix_reason()
        )),
        "{text}"
    );
    let lane = LaneId::new("build", 1);
    let (text, _) = pick_read_answer(Pick::One, Some(&lane), &loaded, &read).unwrap();
    assert!(
        text.contains("a waits: fix fixes#3 comes before it"),
        "{text}"
    );
}

#[test]
fn a_dry_run_while_an_extension_is_not_ready_shows_why_for_every_lane() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let mut loaded = loaded(vec![crate::dispatcher_tests::leaf("a")]);
    let extension = Arc::new(HoldExtension::default());
    *extension.not_ready.lock().unwrap() = Some("the fix queue is not read yet".to_string());
    let read = read_with(&writer, &extension, &loaded);
    loaded.options = options_over(&loaded, &read);
    assert!(loaded.options.holds.is_empty());

    let (text, doc) = pick_read_answer(Pick::DryRun, None, &loaded, &read).unwrap();
    assert_eq!(
        text,
        "build-1: does not pick yet (the fix queue is not read yet)"
    );
    assert_eq!(doc["not_ready"], "the fix queue is not read yet");
    let lane = LaneId::new("build", 1);
    let (text, _) = pick_read_answer(Pick::One, Some(&lane), &loaded, &read).unwrap();
    assert!(text.contains("does not pick yet"), "{text}");
}
