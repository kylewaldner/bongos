//! Tests of the data the Lanes view and the dry-run buffer read: the dry-run lines
//! with nothing written, the rows, the summary, the `wait_text` registry and the gate
//! notification.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_lanes_model::{
    Author, EdgeKind, JobRecord, LaneId, LaneRecord, LaneState, LanesState, OpenTodo, OwnerRecord,
    OwnerState, PickEdge, PickGraph, PickOptions, PickTask, RunSubject, TaskId, WaitReason,
    explain, parse,
};
use gpui::TestAppContext;
use serde_json::Value;
use tempfile::TempDir;

use bongos_lanes::PickExtension;
use bongos_lanes::WaitTextFormatters;
use bongos_lanes::notify::record_gate;
use bongos_lanes::test_support::{SINCE, writer};
use bongos_lanes::{DispatcherPhase, LaneStatus, LanesStatus};
use bongos_lanes::{DryRunInputs, dry_run_buffer, dry_run_text, idle_reasons};
use bongos_lanes::{
    HandoverNote, KindCount, SummaryInputs, SummarySection, SummarySections, summary_text,
};
use bongos_lanes::{RowFacts, lanes_view_rows};
use bongos_lanes::{StatusFacts, status_doc_with};
use bongos_lanes::{read_state, write_state};

fn leaf(id: &str, name: &str) -> PickTask {
    let mut task = PickTask::leaf(id);
    task.name = name.to_string();
    task.open_todo = Some(OpenTodo {
        index: 0,
        name: "implement".to_string(),
        workflow: Some("implement step".to_string()),
    });
    task
}

fn running_lane(index: u32, task: &str) -> (LaneRecord, OwnerRecord) {
    let id = LaneId::new("build", index);
    let mut record = LaneRecord::new(&id, LaneState::Running);
    record.job = Some(JobRecord {
        run_id: "run-1".to_string(),
        subject: RunSubject::Task(TaskId::new(task)),
        workflow: "implement step".to_string(),
        started: SINCE.to_string(),
        definition_commit: None,
        extension: None,
    });
    let owner = OwnerRecord {
        lane: Some(id.clone()),
        state: OwnerState::Active,
        since: SINCE.to_string(),
        by: Author::Lane(id),
        reason: None,
        prepared_commit: None,
        refreshed: false,
    };
    (record, owner)
}

/// Only `build-1` is busy, on "Usage events"; "Invoice export" waits for it; "Search index" is
/// free for `build-2`; `build-3` finds nothing.
struct Fixture {
    graph: PickGraph,
    state: LanesState,
    table: bongos_lanes_model::LaneTable,
    options: PickOptions,
}

fn fixture() -> Fixture {
    let mut invoice = leaf("invoice", "Invoice export");
    invoice.edges.push(PickEdge {
        kind: EdgeKind::After,
        target: TaskId::new("usage"),
        unblock: "merged".to_string(),
        reached: false,
        progress: "step 5 of 8 not done".to_string(),
    });
    let graph = PickGraph::new(
        ["usage", "search", "invoice"].map(TaskId::new).to_vec(),
        [
            leaf("usage", "Usage events"),
            leaf("search", "Search index"),
            invoice,
        ],
    );
    let (record, owner) = running_lane(1, "usage");
    let mut state = LanesState::default();
    state.lanes.insert(record.id(), record);
    state.owners.insert(TaskId::new("usage"), owner);
    for index in [2, 3] {
        let id = LaneId::new("build", index);
        state
            .lanes
            .insert(id.clone(), LaneRecord::new(&id, LaneState::Idle));
    }
    Fixture {
        graph,
        state,
        table: parse("schema = 1\n[[kind]]\nname = \"build\"\ncount = 3\n").unwrap(),
        options: PickOptions::default(),
    }
}

fn files_under(root: &Path) -> Vec<(PathBuf, u64)> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in std::fs::read_dir(&folder).unwrap() {
            let entry = entry.unwrap();
            let meta = entry.metadata().unwrap();
            if meta.is_dir() {
                pending.push(entry.path());
            } else {
                found.push((entry.path(), meta.len()));
            }
        }
    }
    found.sort();
    found
}

#[test]
fn the_dry_run_prints_its_lines_and_writes_nothing() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let fixture = fixture();
    writer
        .transact(|tx| write_state(tx, &fixture.state))
        .unwrap();
    let generation = writer.generation().unwrap();
    let files = files_under(root.path());
    let state = writer.read(read_state).unwrap();

    let text = dry_run_buffer(
        &DryRunInputs {
            project: "p",
            graph: &fixture.graph,
            state: &state,
            table: &fixture.table,
            options: &fixture.options,
        },
        &[],
        &WaitTextFormatters::default(),
    );

    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines,
        [
            "build-1 would pick: Usage events    workflow: implement step    rank 1",
            "build-2 would pick: Search index    workflow: implement step    rank 1",
            "build-3 would pick: nothing",
            "waiting:",
            "  Invoice export   waits on usage: step 5 of 8 not done",
            "ready set: 2   critical path: 2 jobs   lanes that can be busy at once: 2",
        ]
    );
    assert_eq!(writer.generation().unwrap(), generation);
    assert_eq!(files_under(root.path()), files);
    assert_eq!(writer.read(read_state).unwrap(), state);
}

struct Lines;

impl PickExtension for Lines {
    fn explain(
        &self,
        _project: &str,
        _state: &LanesState,
        _table: &bongos_lanes_model::LaneTable,
    ) -> Vec<String> {
        vec!["pool gpu: 1 of 1 in use".to_string()]
    }
}

#[test]
fn extension_explain_lines_come_before_the_summary_line() {
    let fixture = fixture();
    let extensions: Vec<Arc<dyn PickExtension>> = vec![Arc::new(Lines)];
    let text = dry_run_buffer(
        &DryRunInputs {
            project: "p",
            graph: &fixture.graph,
            state: &fixture.state,
            table: &fixture.table,
            options: &fixture.options,
        },
        &extensions,
        &WaitTextFormatters::default(),
    );
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[lines.len() - 2], "pool gpu: 1 of 1 in use");
    assert!(lines[lines.len() - 1].starts_with("ready set:"));
}

fn pool_text(reason: &WaitReason) -> Option<String> {
    match reason {
        WaitReason::Pool { name, .. } => {
            Some(format!("waits for a slot in {name} (2 of 2 in use)"))
        }
        _ => None,
    }
}

fn status_with_pool_wait() -> LanesStatus {
    let mut waiting = LaneStatus {
        id: LaneId::new("build", 1),
        state: LaneState::Waiting,
        reason: Some(WaitReason::Pool {
            name: "gpu".to_string(),
            detail: String::new(),
        }),
        task: Some(TaskId::new("usage")),
        pause_requested: false,
        stop_requested: false,
        asked: None,
        job: None,
        jobs_done: 0,
        runs_on: None,
    };
    waiting.asked = Some("approve the merge of Usage events".to_string());
    LanesStatus {
        phase: Some(DispatcherPhase::Running),
        table_commit: None,
        table_wait: None,
        lanes: vec![waiting],
    }
}

#[test]
fn a_registered_wait_text_formatter_supplies_the_pool_text_in_status_and_the_view() {
    let status = status_with_pool_wait();
    let mut formatters = WaitTextFormatters::default();
    let plain = WaitTextFormatters::default();
    assert_eq!(
        plain.text(&WaitReason::Pool {
            name: "gpu".into(),
            detail: String::new(),
        }),
        "waits for pool gpu"
    );
    formatters.add(pool_text);

    let facts = StatusFacts {
        project: "p",
        split: None,
        goal: &|_| None,
        run_lifecycle: &|_| None,
        waits_on_landing: &|_| false,
    };
    let doc = status_doc_with(&status, &facts, &formatters);
    assert_eq!(
        doc["lanes"][0]["reason"],
        Value::String("waits for a slot in gpu (2 of 2 in use)".to_string())
    );

    let rows = lanes_view_rows(
        &status,
        &RowFacts {
            goal: &|_| Some("Usage events".to_string()),
            run_lifecycle: &|_| None,
            exemption: &|_| String::new(),
            group_record: &|_| None,
        },
        None,
        &formatters,
    );
    assert_eq!(
        rows.rows[0].reason.as_deref(),
        Some("waits for a slot in gpu (2 of 2 in use)")
    );
}

// A lane running a branch group's design job shows the job and its workflow on the group's row.
#[test]
fn a_lane_running_a_group_design_shows_the_job_and_its_workflow() {
    use bongos_work_model::groups::{GroupRecord, GroupRunId, Phase};

    let job = |run: &str, extension: Option<&str>| JobRecord {
        run_id: run.to_string(),
        subject: RunSubject::Task(TaskId::new("g")),
        workflow: "group-design".to_string(),
        started: "2026-01-01T00:00:00Z".to_string(),
        definition_commit: None,
        extension: extension.map(str::to_string),
    };
    let lane = |job: JobRecord| LaneStatus {
        id: LaneId::new("build", 1),
        state: LaneState::Running,
        reason: None,
        task: Some(TaskId::new("g")),
        pause_requested: false,
        stop_requested: false,
        asked: None,
        job: Some(job),
        jobs_done: 0,
        runs_on: None,
    };
    let record = GroupRecord {
        design: Phase::Running {
            run: GroupRunId("r1".to_string()),
        },
        ..GroupRecord::default()
    };
    let rows_of = |job: JobRecord| {
        let status = LanesStatus {
            phase: Some(DispatcherPhase::Running),
            table_commit: None,
            table_wait: None,
            lanes: vec![lane(job)],
        };
        let rows = lanes_view_rows(
            &status,
            &RowFacts {
                goal: &|_| None,
                run_lifecycle: &|_| None,
                exemption: &|_| String::new(),
                group_record: &|_| Some(record.clone()),
            },
            None,
            &WaitTextFormatters::default(),
        );
        rows.rows[0].clone()
    };

    let design = rows_of(job("r1", Some("task-group")));
    assert_eq!(design.group_job, Some("design"));
    assert_eq!(
        design.job_text().as_deref(),
        Some("design \u{b7} group-design")
    );
    let update = rows_of(job("r2", Some("task-group")));
    assert_eq!(
        update.job_text().as_deref(),
        Some("update \u{b7} group-design")
    );
    let leaf = rows_of(job("r1", None));
    assert_eq!(leaf.job_text().as_deref(), Some("group-design"));
}

#[gpui::test]
fn the_registry_is_global(cx: &mut TestAppContext) {
    cx.update(|cx| {
        WaitTextFormatters::register(pool_text, cx);
        let text = WaitTextFormatters::global(cx).text(&WaitReason::Pool {
            name: "q".into(),
            detail: String::new(),
        });
        assert!(text.starts_with("waits for a slot in q"));
    });
}

#[test]
fn the_rows_have_a_header_idle_reason_and_a_needs_you_listing() {
    let fixture = fixture();
    let dry = explain(
        &fixture.graph,
        &fixture.state,
        &fixture.table,
        &fixture.options,
    );
    let formatters = WaitTextFormatters::default();
    let idle = idle_reasons(&dry, &formatters);
    assert!(
        idle[&LaneId::new("build", 3)]
            .starts_with("nothing eligible: 1 task waits for dependencies")
    );

    let mut status = status_with_pool_wait();
    status.lanes[0].state = LaneState::Running;
    status.lanes[0].reason = None;
    for index in [2, 3] {
        status.lanes.push(LaneStatus {
            id: LaneId::new("build", index),
            state: LaneState::Idle,
            reason: None,
            task: None,
            pause_requested: false,
            stop_requested: false,
            asked: None,
            job: None,
            jobs_done: 0,
            runs_on: None,
        });
    }
    let rows = lanes_view_rows(
        &status,
        &RowFacts {
            goal: &|task| Some(format!("goal {task}")),
            run_lifecycle: &|_| None,
            exemption: &|_| String::new(),
            group_record: &|_| None,
        },
        Some(&dry),
        &formatters,
    );
    assert_eq!(rows.header, "1 of 3 lanes busy, 2 tasks ready, 1 waiting");
    assert_eq!(rows.dispatcher, "running");
    assert_eq!(rows.rows[0].reason, None);
    assert_eq!(rows.rows[0].goal.as_deref(), Some("goal usage"));
    assert_eq!(
        rows.rows[2].reason,
        idle.get(&LaneId::new("build", 3)).cloned()
    );
    assert_eq!(rows.needs_you.len(), 1);
    assert_eq!(rows.needs_you[0].lane, LaneId::new("build", 1));
    assert_eq!(rows.needs_you[0].text, "approve the merge of Usage events");
    // The text helper is the same one the dry-run buffer uses.
    assert!(dry_run_text(&fixture.graph, &dry, &[], &formatters).contains("waiting:"));
}

struct PoolSection;

impl SummarySection for PoolSection {
    fn title(&self) -> String {
        "pools".to_string()
    }

    fn lines(&self, _cx: &gpui::App) -> Vec<String> {
        vec!["gpu: 2 slots".to_string()]
    }
}

#[gpui::test]
fn the_summary_lists_the_table_sections_and_the_handover_note(cx: &mut TestAppContext) {
    cx.update(|cx| {
        SummarySections::register(Arc::new(PoolSection), cx);
        let sections = SummarySections::sections(cx);
        let none = summary_text(&SummaryInputs::default(), &[], &Default::default(), cx);
        assert!(none.starts_with("no lane table: one lane takes every eligible task"));

        let inputs = SummaryInputs {
            counts: vec![KindCount {
                kind: "build".to_string(),
                count: 3,
                layer: "project profile invoicing".to_string(),
            }],
            handover: HandoverNote {
                window_mode: true,
                runs_in_progress: 2,
            },
            ..SummaryInputs::default()
        };
        let text = summary_text(&inputs, &sections, &Default::default(), cx);
        assert!(text.contains("  3 build, from project profile invoicing"));
        assert!(text.contains("pools:\n  gpu: 2 slots"));
        assert!(text.contains("this window becomes its client"));
        assert!(text.ends_with("2 runs finish their current step first"));
    });
}

#[test]
fn a_gate_is_recorded_exactly_once() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let record = |run: &str, node: &str| {
        writer
            .transact(|tx| record_gate(tx, run, node, "build-2", "needs you", SINCE))
            .unwrap()
    };
    let first = record("run-1", "merge").expect("the first event records the gate");
    assert_eq!(first.key, "gate:run-1/merge");
    assert_eq!(first.source, bongos_notify::Source::LaneGates);
    assert_eq!(
        first.target,
        Some(bongos_notify::Target::Gate {
            run: "run-1".to_string(),
            node: "merge".to_string(),
        })
    );
    assert!(record("run-1", "merge").is_none());
    assert!(record("run-1", "merge").is_none());
    assert!(record("run-1", "deploy").is_some());
    assert!(record("run-2", "merge").is_some());
}

#[test]
fn a_gate_records_nothing_when_its_transaction_fails() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let result = writer.transact::<()>(|tx| {
        let pending = record_gate(tx, "run-1", "merge", "build-2", "needs you", SINCE)?;
        assert!(pending.is_some());
        anyhow::bail!("the transaction fails after the gate was recorded")
    });
    assert!(result.is_err());
    let again = writer
        .transact(|tx| record_gate(tx, "run-1", "merge", "build-2", "needs you", SINCE))
        .unwrap();
    assert!(again.is_some(), "the rolled-back record is gone");
}

const SHIP_FLOW: &str = r#"
schema = 1
name = "ship"
start = "merge"

[nodes.merge]
kind = "program"
use = "merge"
output = { result = { type = "choice", values = ["merged", "conflict"] } }
routes = [{ to = "deploy" }]

[nodes.deploy]
kind = "program"
use = "wait"
with = { condition = "deploy" }
output = { result = { type = "choice", values = ["satisfied", "waiting"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

const GATED_FLOW: &str = r#"
schema = 1
name = "careful"
start = "merge"

[nodes.merge]
kind = "program"
use = "merge"
gate = { when = "before", question = "Merge now?" }
output = { result = { type = "choice", values = ["merged", "conflict"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

const AFTER_GATED_FLOW: &str = r#"
schema = 1
name = "after"
start = "merge"

[nodes.merge]
kind = "program"
use = "merge"
gate = { when = "after", question = "Merged, carry on?" }
output = { result = { type = "choice", values = ["merged", "conflict"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

#[test]
fn a_gate_after_a_step_does_not_make_it_gated() {
    let root = TempDir::new().unwrap();
    let dir = root.path().join("after");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("workflow.toml"), AFTER_GATED_FLOW).unwrap();
    let dirs = bongos_workflow_model::LayerDirs {
        profile: Some(root.path().to_path_buf()),
        ..Default::default()
    };
    let found = crate::ungated_steps(&dirs, &["after".to_string()]);
    assert_eq!(found["after"], vec!["merge".to_string()]);
}

#[test]
fn the_summary_finds_steps_that_merge_or_deploy_without_a_gate() {
    let root = TempDir::new().unwrap();
    for (name, text) in [("ship", SHIP_FLOW), ("careful", GATED_FLOW)] {
        let dir = root.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("workflow.toml"), text).unwrap();
    }
    let dirs = bongos_workflow_model::LayerDirs {
        profile: Some(root.path().to_path_buf()),
        ..Default::default()
    };
    let names = ["careful", "missing", "ship"].map(str::to_string);
    let found = crate::ungated_steps(&dirs, &names);
    assert_eq!(
        found["ship"],
        vec!["merge".to_string(), "deploy".to_string()]
    );
    assert_eq!(found["careful"], Vec::<String>::new());
    assert!(!found.contains_key("missing"));
}

#[test]
fn the_summary_takes_counts_unattended_and_bound_from_their_layers() {
    let table = bongos_lanes::test_support::table(
        r#"schema = 1

[[kind]]
name = "design"
count = 2
unattended = false
rules = ["prepare"]

[[kind]]
name = "build"
count = 3
rules = ["prepare"]

[rules.prepare]
workflow = "ship"
"#,
    );
    let profile = bongos_lanes::test_support::FakeProfile {
        name: Some("fast-box".to_string()),
        counts: [("build".to_string(), 5)].into(),
        ..Default::default()
    };
    let context = crate::SummaryContext {
        project_id: "project-1".to_string(),
        profile: Some(Arc::new(profile)),
        ungated: [("ship".to_string(), vec!["merge".to_string()])].into(),
        within: Some("0193".to_string()),
        project_unattended: None,
    };
    let inputs = crate::summary_inputs(&table, HandoverNote::default(), &context);
    let counts: Vec<_> = inputs
        .counts
        .iter()
        .map(|count| (count.kind.as_str(), count.count, count.layer.as_str()))
        .collect();
    assert_eq!(
        counts,
        [
            ("design", 2, "lanes.toml"),
            ("build", 5, "project profile fast-box")
        ]
    );
    let unattended: Vec<_> = inputs
        .unattended
        .iter()
        .map(|choice| {
            (
                choice.kind.as_str(),
                choice.unattended,
                choice.source.as_str(),
            )
        })
        .collect();
    assert_eq!(
        unattended,
        [
            ("design", false, "lanes.toml"),
            ("build", true, "the project default")
        ]
    );
    assert_eq!(inputs.workflows[0].ungated, vec!["merge".to_string()]);
    assert_eq!(inputs.bound.as_deref(), Some("within 0193"));
}

#[test]
fn the_time_in_job_reads_from_the_given_clock() {
    use bongos_lanes::time_in_job;
    let at = |text: &str| {
        chrono::DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&chrono::Utc)
    };
    let now = at("2026-03-01T11:05:09Z");
    assert_eq!(time_in_job(SINCE, now).as_deref(), Some("1h 05m"));
    assert_eq!(
        time_in_job(SINCE, at("2026-03-01T10:00:45Z")).as_deref(),
        Some("45s")
    );
    assert_eq!(
        time_in_job(SINCE, at("2026-03-01T10:12:59Z")).as_deref(),
        Some("12m")
    );
    // A start in the future, and one that does not parse.
    assert_eq!(
        time_in_job(SINCE, at("2026-03-01T09:00:00Z")).as_deref(),
        Some("0s")
    );
    assert_eq!(time_in_job("yesterday", now), None);
}

fn cannot_arrive(text: &str) -> bongos_work::ItemArrival {
    bongos_work::ItemArrival {
        value: "cannot_arrive",
        text: format!("cannot arrive: {text} (as of 4 s ago)"),
        chain: Some("Usage events waits for a gate".to_string()),
        since: 1_000,
        as_of: 6_000,
    }
}

fn stub_arrival(task: &TaskId) -> Option<bongos_work::ItemArrival> {
    (task.0 == "usage" || task.0 == "invoice").then(|| cannot_arrive("stuck"))
}

#[test]
fn the_status_arrival_object_has_every_key_and_is_absent_without_a_graph() {
    let status = status_with_pool_wait();
    let formatters = WaitTextFormatters::default();
    let facts = StatusFacts {
        project: "p",
        split: None,
        goal: &|_| None,
        run_lifecycle: &|_| None,
        waits_on_landing: &|_| false,
    };
    let doc = bongos_lanes::status_doc_with_arrivals(&status, &facts, &formatters, &stub_arrival);
    assert_eq!(doc["schema"], "lanes-status 1");
    let arrival = doc["lanes"][0]["arrival"].as_object().unwrap();
    let mut keys: Vec<&str> = arrival.keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(keys, ["as_of", "chain", "since", "text", "value"]);
    assert_eq!(arrival["value"], "cannot_arrive");
    assert_eq!(arrival["text"], "cannot arrive: stuck (as of 4 s ago)");
    assert_eq!(arrival["chain"], "Usage events waits for a gate");
    assert_eq!(arrival["since"], 1_000);
    assert_eq!(arrival["as_of"], 6_000);

    // No graph, or the setting off: the key is absent, not null.
    let plain = status_doc_with(&status, &facts, &formatters);
    assert!(
        !plain["lanes"][0]
            .as_object()
            .unwrap()
            .contains_key("arrival")
    );
    let unknown = bongos_lanes::status_doc_with_arrivals(&status, &facts, &formatters, &|_| None);
    assert_eq!(unknown, plain);
}

#[test]
fn the_rows_append_the_arrival_to_a_waiting_lane_and_an_idle_lane_and_are_unchanged_without() {
    let fixture = fixture();
    let dry = explain(
        &fixture.graph,
        &fixture.state,
        &fixture.table,
        &fixture.options,
    );
    let formatters = WaitTextFormatters::default();
    let mut status = status_with_pool_wait();
    status.lanes.push(LaneStatus {
        id: LaneId::new("build", 3),
        state: LaneState::Idle,
        reason: None,
        task: None,
        pause_requested: false,
        stop_requested: false,
        asked: None,
        job: None,
        jobs_done: 0,
        runs_on: None,
    });
    let facts = RowFacts {
        goal: &|_| None,
        run_lifecycle: &|_| None,
        exemption: &|_| String::new(),
        group_record: &|_| None,
    };
    let plain = lanes_view_rows(&status, &facts, Some(&dry), &formatters);
    let with =
        bongos_lanes::lanes_view_rows_with(&status, &facts, Some(&dry), &formatters, &stub_arrival);
    let none =
        bongos_lanes::lanes_view_rows_with(&status, &facts, Some(&dry), &formatters, &|_| None);
    assert_eq!(none, plain);
    let waiting = with.rows[0].reason.clone().unwrap();
    assert_eq!(
        waiting,
        format!(
            "{} - cannot arrive: stuck (as of 4 s ago)\nUsage events waits for a gate",
            plain.rows[0].reason.as_deref().unwrap()
        )
    );
    let idle = with.rows[1].reason.clone().unwrap();
    assert!(
        idle.starts_with(plain.rows[1].reason.as_deref().unwrap()),
        "{idle}"
    );
    assert!(idle.ends_with("\nUsage events waits for a gate"), "{idle}");
}

#[test]
fn the_idle_reason_shows_the_worst_arrival_not_the_first() {
    let waiting = |task: &str| bongos_lanes_model::Waiting {
        task: TaskId(task.to_string()),
        reason: WaitReason::Dependency {
            on: TaskId("base".to_string()),
            progress: String::new(),
        },
    };
    let reasons = [waiting("early"), waiting("late")];
    let arrivals = |task: &TaskId| match task.0.as_str() {
        "early" => Some(bongos_work::ItemArrival {
            value: "will_arrive",
            text: "will arrive: base runs (as of 4 s ago)".to_string(),
            chain: None,
            since: 1_000,
            as_of: 6_000,
        }),
        "late" => Some(cannot_arrive("late is stuck")),
        _ => None,
    };
    let reason =
        bongos_lanes::nothing_reason_with(&reasons, &WaitTextFormatters::default(), &arrivals);
    assert_eq!(
        reason,
        "nothing eligible: 2 tasks wait for dependencies - cannot arrive: late is stuck \
         (as of 4 s ago)\nUsage events waits for a gate"
    );
}

#[test]
fn the_dry_run_appends_the_arrival_under_each_waiting_task() {
    let fixture = fixture();
    let dry = explain(
        &fixture.graph,
        &fixture.state,
        &fixture.table,
        &fixture.options,
    );
    let formatters = WaitTextFormatters::default();
    let plain = dry_run_text(&fixture.graph, &dry, &[], &formatters);
    let with =
        bongos_lanes::dry_run_text_with(&fixture.graph, &dry, &[], &formatters, &stub_arrival);
    let none = bongos_lanes::dry_run_text_with(&fixture.graph, &dry, &[], &formatters, &|_| None);
    assert_eq!(none, plain);
    assert!(
        with.contains(
            " - cannot arrive: stuck (as of 4 s ago)\n    Usage events waits for a gate\n"
        ),
        "{with}"
    );
}

/// The release action the view offers on a halted row, with the same name and field as the hosted
/// commands' action; the real one lives in a crate this one does not depend on.
#[derive(
    Clone,
    Debug,
    Default,
    PartialEq,
    gpui::private::serde::Deserialize,
    gpui::private::schemars::JsonSchema,
    gpui::Action,
)]
#[action(namespace = github)]
#[serde(crate = "gpui::private::serde")]
#[schemars(crate = "gpui::private::schemars")]
struct ReleaseTaskFor {
    task: String,
}

fn halted_row(task: &str, held_by: Option<&str>) -> bongos_lanes::HaltedRow {
    bongos_lanes::HaltedRow {
        task: task.to_string(),
        held_by: held_by.map(str::to_string),
        may_release: held_by.is_none(),
        released: None,
    }
}

#[gpui::test]
fn the_release_entry_dispatches_the_rows_task(cx: &mut TestAppContext) {
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        let action = crate::lanes_view::release_action(&halted_row("task-3", None), cx)
            .expect("a releasable row has an entry");
        assert_eq!(
            action.as_any().downcast_ref::<ReleaseTaskFor>(),
            Some(&ReleaseTaskFor {
                task: "task-3".to_string()
            })
        );
    });
}

#[gpui::test]
fn the_release_entry_is_absent_while_the_action_is_hidden(cx: &mut TestAppContext) {
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        command_palette_hooks::CommandPaletteFilter::update_global(cx, |filter, _| {
            filter.hide_namespace("github");
        });
        assert!(crate::lanes_view::release_action(&halted_row("task-3", None), cx).is_none());
    });
}

#[gpui::test]
fn a_fix_held_row_has_no_release_entry(cx: &mut TestAppContext) {
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        let row = halted_row("task-3", Some("fixes#1"));
        assert!(crate::lanes_view::release_action(&row, cx).is_none());
    });
}
