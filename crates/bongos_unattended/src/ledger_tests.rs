//! The ledger writer: rows rebuilt per run, lane and dispatcher rows, the readers with and
//! without a writer, restart and the snapshot's files. Real SQLite, each project in its own
//! `TempDir`; times are fixed and the runs are synthetic.

#![cfg_attr(not(test), allow(dead_code, unused_imports))]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use bongos_lanes_model::{LaneId, LaneRecord, LaneState, LanesState};
use bongos_project_repo::{
    LedgerAppend, Location, SharedState, SharedWrites, StateApplyHooks, StateError,
    StateExporter as _, StateStore, StateWriter,
};
use bongos_project_repo_model::authority::EngineId;
use bongos_unattended_model::ledger::{
    DispatcherEvent, JobOutcome, Row, StepKind, WaitKind, job_key,
};
use bongos_unattended_model::secrets::SecretPatterns;
use bongos_workflow_model::failure::{Failure, FailureReason};
use bongos_workflow_model::record::{
    EnvWait, Event, NodeKey, Route, RunSubject, RunToml, StartedBy, Tokens, WaitAction, replay,
};
use chrono::{DateTime, Utc};
use gpui::{Task, TestAppContext};
use tempfile::TempDir;

use crate::ledger::{Ledger, LedgerExporter, Rebuild, jobs_in, steps_in, waits_in};

pub(crate) const RUN: &str = "0190aaaa-0000-7000-8000-000000000001";
const OTHER: &str = "0190aaaa-0000-7000-8000-000000000002";

fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .unwrap()
        .with_timezone(&Utc)
}

pub(crate) fn now() -> DateTime<Utc> {
    at("2026-12-01T12:00:00Z")
}

pub(crate) fn location(temp: &TempDir) -> Location {
    let folder = std::fs::canonicalize(temp.path()).unwrap().join("project");
    let location = Location {
        id: "project-1".to_string(),
        folder: folder.clone(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        state: folder.join("state"),
        files: folder.join("files"),
        remote: None,
        converted_from: None,
    };
    std::fs::create_dir_all(&location.state).unwrap();
    std::fs::create_dir_all(&location.files).unwrap();
    location
}

pub fn writer(location: &Location) -> Arc<StateWriter> {
    Arc::new(StateStore::open_writer_with_hooks(location, &StateApplyHooks::new()).unwrap())
}

pub(crate) fn run_toml(id: &str, created: &str) -> RunToml {
    RunToml {
        schema: 1,
        id: id.to_string(),
        workflow: "ship".to_string(),
        layer: "project".to_string(),
        subject: RunSubject::Task {
            id: "task-1".to_string(),
        },
        task_id: "task-1".to_string(),
        created: created.to_string(),
        started_by: StartedBy::Lane,
        parent: None,
        lane: None,
        unattended: None,
        origin: None,
        tree: None,
        definitions: None,
        env: Vec::new(),
        lane_dirs: BTreeMap::new(),
        todo: None,
        repos: Vec::new(),
        inputs: Vec::new(),
        attempts: Vec::new(),
        test_mode: false,
        pass_limits: Vec::new(),
        node_tiers: Vec::new(),
    }
}

fn key() -> NodeKey {
    NodeKey::new("work", 1)
}

/// A run stopped at a usage limit: one try, one wait, one probe, a secret in a wait text.
pub(crate) fn limited_run() -> Vec<Event> {
    let limit = Failure::new(
        FailureReason::UsageLimit,
        Some(key()),
        "limit reached for tok_AbCdEfGhIjKl",
    );
    vec![
        Event::Created,
        Event::NodeRouted {
            key: key(),
            route: Route {
                tier: "light".to_string(),
                runner: "claude".to_string(),
                model: Some("model-light".to_string()),
                effort: None,
                rule: "rule-1".to_string(),
                escalated_from: None,
            },
            commit: String::new(),
            effort_dropped: false,
        },
        Event::NodeStarted {
            key: key(),
            try_number: 1,
            pid: 0,
            pid_start_time: 0,
        },
        Event::NodeFinished {
            key: key(),
            try_number: 1,
            result: None,
            failure: Some(limit.clone()),
            cost_usd: 0.25,
            turns: Some(2),
            elapsed_ms: 60_000,
            session_id: Some("sess-1".to_string()),
            confinement_refusals: Vec::new(),
            tokens: Some(Tokens {
                input: 10,
                output: 5,
                cache_read: 0,
                cache_write: 0,
            }),
            stop: Default::default(),
        },
        Event::UsageLimited {
            key: key(),
            runner: "claude".to_string(),
            resets_at: None,
            session_id: Some("sess-1".to_string()),
        },
        Event::EnvWaitStarted {
            key: Some(key()),
            wait: EnvWait::for_failure(&limit, WaitAction::Wait, "2026-12-01T11:00:00Z"),
        },
        Event::UsageProbe {
            ok: false,
            cost_usd: 0.0,
        },
    ]
}

pub(crate) fn rebuild(ledger: &Ledger, id: &str, created: &str, events: &[Event]) -> bool {
    let patterns = SecretPatterns::compile(&[bongos_unattended_model::secrets::PatternList::new(
        bongos_unattended_model::secrets::PROJECT_LIST,
        &["tok_[A-Za-z0-9]{12}".to_string()],
    )]);
    let logs = BTreeMap::new();
    ledger
        .rebuild_run(
            &run_toml(id, created),
            &replay(events),
            events,
            &Rebuild {
                now: now(),
                patterns: &patterns,
                tier_order: &[],
                policy_logs: &logs,
                refusal_retention_days: 90,
                task: None,
                graph_cannot_arrive: None,
            },
        )
        .unwrap()
}

#[test]
fn a_run_is_kept_as_one_job_row_with_its_steps_and_waits() {
    let temp = TempDir::new().unwrap();
    let ledger = Ledger::new(writer(&location(&temp)));
    assert!(rebuild(
        &ledger,
        RUN,
        "2026-12-01T10:00:00Z",
        &limited_run()
    ));
    let jobs = ledger.jobs(None).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].run, RUN);
    assert_eq!(jobs[0].outcome, JobOutcome::Waiting);
    assert_eq!(jobs[0].tier_max.as_deref(), Some("light"));
    assert_eq!(jobs[0].model.as_deref(), Some("model-light"));
    assert!((jobs[0].minutes_waiting - 60.0).abs() < 1e-9);
    assert_eq!(jobs[0].tokens.input, 10);

    let steps = ledger.steps(RUN).unwrap();
    let kinds: Vec<StepKind> = steps.iter().map(|step| step.kind).collect();
    assert_eq!(kinds, [StepKind::Probe, StepKind::Agent]);
    let probe = steps
        .iter()
        .find(|step| step.kind == StepKind::Probe)
        .unwrap();
    assert_eq!(probe.tokens, Tokens::default());

    let waits = ledger.waits(Some(RUN)).unwrap();
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0].kind, WaitKind::Environment);
    assert!(!waits[0].waits_for.contains("tok_AbCdEfGhIjKl"));
    assert_eq!(ledger.waits(None).unwrap(), waits);
    assert_eq!(ledger.waits(Some(OTHER)).unwrap(), []);
    assert!(ledger.samples().unwrap().is_empty());
    assert!(
        ledger
            .throughput(None, &[], now())
            .unwrap()
            .lanes
            .is_empty()
    );

    // No row of the store holds the seeded secret, in any namespace of the ledger.
    let stored = ledger
        .writer()
        .read(|read| {
            Ok(read
                .kv("ledger")
                .scan("")?
                .into_iter()
                .map(|(key, value)| format!("{key} {value}"))
                .collect::<Vec<_>>()
                .join("\n"))
        })
        .unwrap();
    assert!(!stored.contains("tok_AbCdEfGhIjKl"), "{stored}");
    assert!(stored.contains("[redacted: secret pattern 1"), "{stored}");
}

#[test]
fn a_rebuild_that_changes_nothing_writes_nothing_and_one_that_changes_replaces() {
    let temp = TempDir::new().unwrap();
    let ledger = Ledger::new(writer(&location(&temp)));
    rebuild(&ledger, RUN, "2026-12-01T10:00:00Z", &limited_run());
    let mut events = ledger.writer().subscribe();
    assert!(!rebuild(
        &ledger,
        RUN,
        "2026-12-01T10:00:00Z",
        &limited_run()
    ));
    assert!(events.try_recv().is_err());

    // The wait clears: its row gets its end, no row is left over.
    let mut cleared = limited_run();
    cleared.push(Event::EnvWaitCleared {
        key: Some(key()),
        by: bongos_workflow_model::record::ClearedBy::Probe,
        at: Some("2026-12-01T11:20:00Z".to_string()),
    });
    assert!(rebuild(&ledger, RUN, "2026-12-01T10:00:00Z", &cleared));
    let waits = ledger.waits(Some(RUN)).unwrap();
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0].until.as_deref(), Some("2026-12-01T11:20:00Z"));
    // A run's rows are its own: another run is untouched.
    rebuild(&ledger, OTHER, "2026-12-01T09:00:00Z", &[Event::Created]);
    let runs: Vec<String> = ledger
        .jobs(None)
        .unwrap()
        .into_iter()
        .map(|job| job.run)
        .collect();
    assert_eq!(runs, [RUN, OTHER]);
    let since = ledger.jobs(Some(at("2026-12-01T09:30:00Z"))).unwrap();
    assert_eq!(since.len(), 1);
}

#[test]
fn heals_are_set_through_the_ledger_and_kept_by_a_rebuild() {
    let temp = TempDir::new().unwrap();
    let ledger = Ledger::new(writer(&location(&temp)));
    assert!(!ledger.set_heals(RUN, 1).unwrap());
    rebuild(&ledger, RUN, "2026-12-01T10:00:00Z", &limited_run());
    assert_eq!(ledger.jobs(None).unwrap()[0].heals, None);
    assert!(ledger.set_heals(RUN, 3).unwrap());
    let mut more = limited_run();
    more.push(Event::UsageProbe {
        ok: true,
        cost_usd: 0.0,
    });
    rebuild(&ledger, RUN, "2026-12-01T10:00:00Z", &more);
    let job = ledger.jobs(None).unwrap().remove(0);
    assert_eq!(job.heals, Some(3));
    assert_eq!(ledger.steps(RUN).unwrap().len(), 3);
}

#[test]
fn rows_survive_a_restart_and_read_with_no_writer() {
    let temp = TempDir::new().unwrap();
    let location = location(&temp);
    let ledger = Ledger::new(writer(&location));
    rebuild(&ledger, RUN, "2026-12-01T10:00:00Z", &limited_run());
    let before = ledger.jobs(None).unwrap();

    // A reader of the same state sees the rows while the writer still runs.
    let reader = StateStore::open_reader(&location).unwrap();
    assert_eq!(reader.read(|read| jobs_in(read, None)).unwrap(), before);
    assert_eq!(reader.read(|read| steps_in(read, RUN)).unwrap().len(), 2);
    assert_eq!(reader.read(|read| waits_in(read, None)).unwrap().len(), 1);
    drop(reader);

    drop(ledger);
    let restarted = Ledger::new(writer(&location));
    assert_eq!(restarted.jobs(None).unwrap(), before);
    // The restarted writer rebuilds the same rows, so nothing is written.
    assert!(!rebuild(
        &restarted,
        RUN,
        "2026-12-01T10:00:00Z",
        &limited_run()
    ));
}

#[test]
fn rows_restore_from_a_snapshot() {
    let temp = TempDir::new().unwrap();
    let ledger = Ledger::new(writer(&location(&temp)));
    rebuild(&ledger, RUN, "2026-12-01T10:00:00Z", &limited_run());
    rebuild(&ledger, OTHER, "2026-11-30T10:00:00Z", &[Event::Created]);
    ledger.set_heals(RUN, 2).unwrap();
    let files = ledger
        .writer()
        .read(|read| LedgerExporter.export(read))
        .unwrap();
    let names: Vec<&str> = files.iter().map(|(path, _)| path.as_unix_str()).collect();
    assert_eq!(
        names,
        [
            "ledger/jobs-2026-11.tsv",
            "ledger/jobs-2026-12.tsv",
            "ledger/waits.tsv",
            "ledger/refusals-summary.tsv",
            "ledger/samples-summary.tsv"
        ]
    );

    let other = TempDir::new().unwrap();
    let restored = Ledger::new(writer(&location(&other)));
    // Whatever was there before is replaced by the snapshot's rows.
    rebuild(
        &restored,
        "0190aaaa-0000-7000-8000-0000000000ff",
        "2026-01-01T00:00:00Z",
        &[Event::Created],
    );
    restored
        .writer()
        .transact(|tx| LedgerExporter.import(tx, &files))
        .unwrap();
    assert_eq!(restored.jobs(None).unwrap(), ledger.jobs(None).unwrap());
    assert_eq!(restored.steps(RUN).unwrap(), ledger.steps(RUN).unwrap());
    assert_eq!(restored.waits(None).unwrap(), ledger.waits(None).unwrap());
    assert_eq!(restored.jobs(None).unwrap().len(), 2);
    assert_eq!(restored.jobs(None).unwrap()[0].heals, Some(2));

    // A file of another state refuses the import and changes nothing.
    let mut bad = files.clone();
    bad.push((
        util::rel_path::RelPath::unix("ledger/other.txt")
            .unwrap()
            .to_rel_path_buf(),
        String::new(),
    ));
    assert!(
        restored
            .writer()
            .transact(|tx| LedgerExporter.import(tx, &bad))
            .is_err()
    );
    assert_eq!(restored.jobs(None).unwrap().len(), 2);
    assert!(
        restored
            .writer()
            .read(|read| Ok(read.kv("ledger").get(&job_key(RUN))?.is_some()))
            .unwrap()
    );
}

fn lanes(state: LaneState) -> LanesState {
    let id = LaneId::new("build", 1);
    let mut lanes = LanesState::default();
    lanes.lanes.insert(id.clone(), LaneRecord::new(&id, state));
    lanes
}

#[test]
fn lane_rows_are_written_when_a_lane_changes_and_the_dispatcher_is_noted() {
    let temp = TempDir::new().unwrap();
    let ledger = Ledger::new(writer(&location(&temp)));
    assert_eq!(
        ledger
            .record_lanes(
                &lanes(LaneState::Idle),
                at("2026-12-01T10:00:00Z"),
                &SecretPatterns::default()
            )
            .unwrap(),
        1
    );
    // The same state again is no new row.
    assert_eq!(
        ledger
            .record_lanes(
                &lanes(LaneState::Idle),
                at("2026-12-01T10:05:00Z"),
                &SecretPatterns::default()
            )
            .unwrap(),
        0
    );
    assert_eq!(
        ledger
            .record_lanes(
                &lanes(LaneState::Running),
                at("2026-12-01T10:10:00Z"),
                &SecretPatterns::default()
            )
            .unwrap(),
        1
    );
    ledger
        .dispatcher_event(
            DispatcherEvent::Started,
            "abc123",
            at("2026-12-01T09:59:00Z"),
        )
        .unwrap();
    ledger
        .dispatcher_event(DispatcherEvent::Ended, "abc123", at("2026-12-01T11:00:00Z"))
        .unwrap();
    let (lane_rows, dispatcher_rows) = ledger
        .writer()
        .read(|read| {
            Ok((
                crate::ledger::lane_rows_in(read)?,
                crate::ledger::dispatcher_rows_in(read)?,
            ))
        })
        .unwrap();
    let states: Vec<(&str, &str)> = lane_rows
        .iter()
        .map(|row| (row.lane.as_str(), row.state.as_str()))
        .collect();
    assert_eq!(states, [("build-1", "idle"), ("build-1", "running")]);
    let events: Vec<(DispatcherEvent, &str)> = dispatcher_rows
        .iter()
        .map(|row| (row.event, row.table_commit.as_str()))
        .collect();
    assert_eq!(
        events,
        [
            (DispatcherEvent::Started, "abc123"),
            (DispatcherEvent::Ended, "abc123")
        ]
    );
    // Lane and dispatcher rows are no job's.
    assert!(ledger.jobs(None).unwrap().is_empty());
}

// The first-try pass rate and cost per tier and step kind are read from the rows the writer kept:
// the job rows name the workflow and the step rows the node and tier.
#[test]
fn the_ledger_reads_the_first_try_results_of_its_agent_steps() {
    use bongos_unattended_model::ledger::{JobRow, Row, StepRow};
    use serde_json::json;

    let temp = TempDir::new().unwrap();
    let ledger = Ledger::new(writer(&location(&temp)));
    let job: JobRow = serde_json::from_value(json!({
        "run": RUN, "workflow": "ship", "subject": "project:p",
        "started": "2026-12-01T10:00:00Z", "outcome": "succeeded",
    }))
    .unwrap();
    let step = |try_number: u32, outcome: &str, cost: f64| -> Row {
        Row::Step(
            serde_json::from_value::<StepRow>(json!({
                "run": RUN, "key": "write#1", "try": try_number, "node": "write",
                "kind": "agent", "tier": "light", "cost_usd": cost, "outcome": outcome,
            }))
            .unwrap(),
        )
    };
    ledger
        .replace_run(
            RUN,
            &[
                Row::Job(job),
                step(1, "failed", 1.0),
                step(2, "succeeded", 3.0),
            ],
        )
        .unwrap();
    let stats = ledger.writer().read(crate::ledger::try_stats_in).unwrap();
    let nodes = [(
        "write".to_string(),
        bongos_workflow_model::StepKind::EditCode,
    )];
    let history = stats.history("ship", &nodes);
    assert_eq!(history.pass_rate("light", "edit_code"), Some(0.0));
    assert_eq!(history.mean_cost("light", "edit_code"), Some(2.0));
}

// The tool policy buffer's finished refusals are the ledger's refusal rows as hook lines, in order
// within each step key, with a refusal row of a tally (no tool or rule) kept as it is.
#[test]
fn the_ledger_refusal_rows_read_as_the_hook_lines_of_their_step() {
    use bongos_unattended_model::ledger::{RefusalRow, Row};

    let temp = TempDir::new().unwrap();
    let ledger = Ledger::new(writer(&location(&temp)));
    let refusal = |key: &str, n: u32, command: &str, rule: &str| RefusalRow {
        run: RUN.to_string(),
        key: key.to_string(),
        n,
        at: format!("2026-12-01T10:00:0{n}Z"),
        tool: "Bash".to_string(),
        command_redacted: command.to_string(),
        rule: rule.to_string(),
        decision: "refuse".to_string(),
    };
    ledger
        .replace_run(
            RUN,
            &[
                Row::Refusal(refusal("work#1", 2, "second", "no-tree-search")),
                Row::Refusal(refusal("work#1", 1, "first", "no-tree-search")),
                Row::Refusal(refusal("review#1", 1, "tallied", "")),
            ],
        )
        .unwrap();
    let rows = ledger
        .writer()
        .read(|read| crate::ledger::refusals_in(read, RUN))
        .unwrap();
    let lines = crate::ledger::refusal_lines(rows);
    let work: Vec<&str> = lines["work#1"]
        .iter()
        .map(|line| line.command.as_str())
        .collect();
    assert_eq!(work, ["first", "second"]);
    assert_eq!(lines["work#1"][0].rule.as_deref(), Some("no-tree-search"));
    assert_eq!(lines["work#1"][0].decision, "refuse");
    assert_eq!(lines["review#1"][0].rule, None);
    assert_eq!(lines.len(), 2);
}

/// A remote that records each append and refuses the first `refusals` of them as unreachable.
#[derive(Default)]
struct FakeRemote {
    appended: Mutex<Vec<(String, String)>>,
    refusals: Mutex<u32>,
}

impl SharedState for FakeRemote {
    fn read_fresh(
        &self,
        _keys: &[bongos_project_repo_model::authority::RecordKey],
    ) -> Task<anyhow::Result<bongos_project_repo::Fresh>> {
        Task::ready(Ok(Default::default()))
    }

    fn swap(
        &self,
        _writes: Vec<bongos_project_repo::RecordWrite>,
    ) -> Task<Result<bongos_project_repo::Swapped, StateError>> {
        Task::ready(Ok(Default::default()))
    }

    fn append(&self, append: LedgerAppend) -> Task<Result<(), StateError>> {
        let mut refusals = self.refusals.lock().unwrap();
        if *refusals > 0 {
            *refusals -= 1;
            return Task::ready(Err(StateError::RemoteUnreachable("down".to_string())));
        }
        self.appended
            .lock()
            .unwrap()
            .push((append.engine.as_str().to_string(), append.entry));
        Task::ready(Ok(()))
    }
}

fn remote_ledger(temp: &TempDir, remote: &Arc<FakeRemote>, cx: &TestAppContext) -> Ledger {
    Ledger::with_shared(
        writer(&location(temp)),
        SharedWrites::Remote(remote.clone()),
        EngineId::new("laptop").unwrap(),
        cx.executor(),
    )
}

fn started_at(ledger: &Ledger, time: &str) {
    ledger
        .dispatcher_event(DispatcherEvent::Started, "", at(time))
        .unwrap();
}

#[gpui::test]
async fn rows_append_to_the_engines_remote_ledger_in_order_exactly_once(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let remote = Arc::new(FakeRemote::default());
    let ledger = remote_ledger(&temp, &remote, cx);
    started_at(&ledger, "2026-12-01T09:00:00Z");
    started_at(&ledger, "2026-12-01T09:01:00Z");
    started_at(&ledger, "2026-12-01T09:02:00Z");
    cx.run_until_parked();
    let appended = remote.appended.lock().unwrap().clone();
    assert_eq!(appended.len(), 3, "{appended:?}");
    assert!(appended.iter().all(|(engine, _)| engine == "laptop"));
    for (line, time) in appended.iter().zip(["09:00:00", "09:01:00", "09:02:00"]) {
        assert!(line.1.contains(time), "{line:?}");
    }
    // The local rows are written as before.
    let rows = ledger
        .writer()
        .read(crate::ledger::dispatcher_rows_in)
        .unwrap();
    assert_eq!(rows.len(), 3);
    cx.run_until_parked();
    assert_eq!(remote.appended.lock().unwrap().len(), 3);
}

#[gpui::test]
async fn a_failed_append_is_retried_at_the_next_row_without_blocking(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let remote = Arc::new(FakeRemote::default());
    *remote.refusals.lock().unwrap() = 1;
    let ledger = remote_ledger(&temp, &remote, cx);
    started_at(&ledger, "2026-12-01T09:00:00Z");
    cx.run_until_parked();
    // The remote refused, the run went on and the local row is there.
    assert!(remote.appended.lock().unwrap().is_empty());
    assert_eq!(
        ledger
            .writer()
            .read(crate::ledger::dispatcher_rows_in)
            .unwrap()
            .len(),
        1
    );
    started_at(&ledger, "2026-12-01T09:01:00Z");
    cx.run_until_parked();
    let appended = remote.appended.lock().unwrap().clone();
    assert_eq!(appended.len(), 2, "{appended:?}");
    assert!(appended[0].1.contains("09:00:00"), "{appended:?}");
    assert!(appended[1].1.contains("09:01:00"), "{appended:?}");
}

#[gpui::test]
async fn under_the_transaction_nothing_is_appended(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let ledger = Ledger::with_shared(
        writer(&location(&temp)),
        SharedWrites::InTransaction,
        EngineId::new("laptop").unwrap(),
        cx.executor(),
    );
    started_at(&ledger, "2026-12-01T09:00:00Z");
    cx.run_until_parked();
    assert_eq!(
        ledger
            .writer()
            .read(crate::ledger::dispatcher_rows_in)
            .unwrap()
            .len(),
        1
    );
}

/// An authority system that writes shared state on `state`, and is otherwise the local one.
struct RemoteSystem {
    local: bongos_project_repo::LocalAuthority,
    state: Arc<FakeRemote>,
}

impl bongos_project_repo::AuthoritySystem for RemoteSystem {
    fn engine_id(&self) -> &EngineId {
        self.local.engine_id()
    }

    fn record(&self) -> &bongos_project_repo_model::authority::AuthorityRecord {
        self.local.record()
    }

    fn sentence(&self) -> String {
        "a remote in a test".to_string()
    }

    fn shared(&self) -> SharedWrites {
        SharedWrites::Remote(self.state.clone())
    }

    fn landing(&self) -> bongos_project_repo::LandingRoute {
        self.local.landing()
    }

    fn locks(&self) -> Option<Arc<dyn bongos_project_repo::SharedLocks>> {
        None
    }

    fn provenance(&self, namespace: &str) -> bongos_project_repo_model::authority::Provenance {
        self.local.provenance(namespace)
    }

    fn approvals_here(&self) -> bool {
        true
    }

    fn readiness(
        &self,
        env: &bongos_project_repo::EngineEnvironment,
    ) -> Task<Vec<bongos_project_repo::Missing>> {
        self.local.readiness(env)
    }

    fn refresh(&self) -> Task<anyhow::Result<bongos_project_repo::RefreshReport>> {
        self.local.refresh()
    }

    fn handoff(&self) -> Arc<dyn bongos_project_repo::HandoffSide> {
        self.local.handoff()
    }
}

/// A project repository of its own id over a fresh writer, with `system` opened as its authority.
fn repo_with(
    temp: &TempDir,
    id: &str,
    system: Option<Arc<dyn bongos_project_repo::AuthoritySystem>>,
) -> (bongos_project_repo::ProjectRepo, Arc<StateWriter>) {
    let mut location = location(temp);
    location.id = id.to_string();
    let writer = writer(&location);
    let repo = bongos_project_repo::ProjectRepo::new(
        location,
        bongos_project_repo::Git::at(std::path::PathBuf::from("git")),
    )
    .with_state(bongos_project_repo::StateHandle::Writer(writer.clone()));
    if let Some(system) = system {
        repo.use_authority(system);
    }
    (repo, writer)
}

fn laptop() -> EngineId {
    EngineId::new("laptop").unwrap()
}

#[gpui::test]
async fn under_a_remote_authority_the_repos_ledger_appends_to_the_engines_ref(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let remote = Arc::new(FakeRemote::default());
    let system = Arc::new(RemoteSystem {
        local: bongos_project_repo::LocalAuthority::new(laptop(), Default::default()),
        state: remote.clone(),
    });
    let (repo, writer) = repo_with(&temp, "ledger-remote-repo", Some(system));
    let ledger = crate::ledger::ledger_for_repo(&repo, writer, &cx.executor());
    assert!(ledger.appends_remotely());
    started_at(&ledger, "2026-12-01T09:00:00Z");
    cx.run_until_parked();
    let appended = remote.appended.lock().unwrap().clone();
    assert_eq!(appended.len(), 1, "{appended:?}");
    assert_eq!(appended[0].0, "laptop");
    assert!(appended[0].1.contains("09:00:00"), "{appended:?}");
}

#[gpui::test]
async fn under_a_local_or_no_authority_the_repos_ledger_stays_local(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let local: Arc<dyn bongos_project_repo::AuthoritySystem> = Arc::new(
        bongos_project_repo::LocalAuthority::new(laptop(), Default::default()),
    );
    let (repo, writer) = repo_with(&temp, "ledger-local-repo", Some(local));
    let ledger = crate::ledger::ledger_for_repo(&repo, writer, &cx.executor());
    assert!(!ledger.appends_remotely());
    started_at(&ledger, "2026-12-01T09:00:00Z");
    assert_eq!(
        ledger
            .writer()
            .read(crate::ledger::dispatcher_rows_in)
            .unwrap()
            .len(),
        1
    );

    let temp = TempDir::new().unwrap();
    let (repo, writer) = repo_with(&temp, "ledger-unopened-repo", None);
    let ledger = crate::ledger::ledger_for_repo(&repo, writer, &cx.executor());
    assert!(!ledger.appends_remotely());
}

#[gpui::test]
async fn the_ledgers_of_one_project_send_their_rows_through_one_queue_in_order(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let remote = Arc::new(FakeRemote::default());
    let writer = writer(&location(&temp));
    let side = || {
        Some(bongos_lanes::RemoteAuthority {
            engine: laptop(),
            state: remote.clone(),
            retry: Default::default(),
        })
    };
    const PROJECT: &str = "ledger-one-queue";
    *remote.refusals.lock().unwrap() = 1;
    let first = Ledger::of_project(PROJECT, writer.clone(), side(), &cx.executor());
    started_at(&first, "2026-12-01T09:00:00Z");
    cx.run_until_parked();
    assert!(remote.appended.lock().unwrap().is_empty());

    // Another ledger of the project sends the row the first one left pending, then its own.
    let second = Ledger::of_project(PROJECT, writer, side(), &cx.executor());
    started_at(&second, "2026-12-01T09:01:00Z");
    cx.run_until_parked();
    let appended = remote.appended.lock().unwrap().clone();
    assert_eq!(appended.len(), 2, "{appended:?}");
    assert!(appended[0].1.contains("09:00:00"), "{appended:?}");
    assert!(appended[1].1.contains("09:01:00"), "{appended:?}");
}

#[gpui::test]
async fn a_job_row_names_its_system_and_mirrors_with_its_hosted_fields(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let remote = Arc::new(FakeRemote::default());
    let fake_env = |name: &str| {
        (name == crate::ledger::HOSTED_RUN_URL_ENV)
            .then(|| "https://example.test/runs/9".to_string())
    };
    let stamp = crate::ledger::RowStamp::new("github", "1.2.3".to_string(), fake_env);
    let ledger = remote_ledger(&temp, &remote, cx).with_stamp(stamp);
    assert!(rebuild(
        &ledger,
        RUN,
        "2026-12-01T10:00:00Z",
        &limited_run()
    ));
    cx.run_until_parked();
    let job = ledger.jobs(None).unwrap().remove(0);
    assert_eq!(job.system, "github");
    assert_eq!(job.bongos_version, "1.2.3");
    assert_eq!(job.run_url, "https://example.test/runs/9");
    assert_eq!(job.runs_on, "");
    let appended = remote.appended.lock().unwrap().clone();
    let line = appended
        .iter()
        .find(|(_, entry)| entry.starts_with("job/"))
        .expect("the job row was mirrored");
    assert!(line.1.contains("system = \"github\""), "{line:?}");
    assert!(
        line.1.contains("run_url = \"https://example.test/runs/9\""),
        "{line:?}"
    );
    assert!(line.1.contains("bongos_version = \"1.2.3\""), "{line:?}");
    assert!(line.1.contains("runs_on = \"\""), "{line:?}");
}

#[test]
fn a_local_ledger_writes_system_local_and_no_run_url() {
    let temp = TempDir::new().unwrap();
    let ledger = Ledger::new(writer(&location(&temp)));
    assert!(rebuild(
        &ledger,
        RUN,
        "2026-12-01T10:00:00Z",
        &limited_run()
    ));
    let job = ledger.jobs(None).unwrap().remove(0);
    assert_eq!(job.system, "local");
    assert_eq!(job.run_url, "");
    let none = crate::ledger::RowStamp::new("local", String::new(), |_| None);
    assert_eq!(none.run_url, "");
}

#[test]
fn a_lane_jobs_row_names_where_its_lane_runs() {
    let temp = TempDir::new().unwrap();
    let ledger = Ledger::new(writer(&location(&temp)));
    let mut state = lanes(LaneState::Idle);
    let id = LaneId::new("build", 1);
    state.lanes.get_mut(&id).unwrap().runs_on = Some("ubuntu-latest".to_string());
    ledger
        .writer()
        .transact(|tx| bongos_lanes::write_state(tx, &state))
        .unwrap();
    let rebuild_with_lane = |lane: &str| {
        let mut run = run_toml(RUN, "2026-12-01T10:00:00Z");
        run.lane = Some(bongos_workflow_model::record::LaneRef {
            id: lane.to_string(),
            kind: "build".to_string(),
        });
        let events = limited_run();
        let logs = BTreeMap::new();
        ledger
            .rebuild_run(
                &run,
                &replay(&events),
                &events,
                &Rebuild {
                    now: now(),
                    patterns: &SecretPatterns::default(),
                    tier_order: &[],
                    policy_logs: &logs,
                    refusal_retention_days: 90,
                    task: None,
                    graph_cannot_arrive: None,
                },
            )
            .unwrap();
        ledger.jobs(None).unwrap().remove(0).runs_on
    };
    assert_eq!(rebuild_with_lane(&id.to_string()), "ubuntu-latest");
    // A lane the state does not hold runs nowhere the ledger knows.
    assert_eq!(rebuild_with_lane("build-9"), "");
}

/// A job row as one line of a remote ledger, the way the ledger mirrors it.
fn job_line(job: &bongos_unattended_model::ledger::JobRow) -> String {
    let value = Row::Job(job.clone()).to_value().unwrap();
    format!("{} {value}", job_key(&job.run))
}

#[gpui::test]
async fn remote_jobs_keeps_the_newest_line_of_each_row_key(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let remote = Arc::new(FakeRemote::default());
    let stamp = crate::ledger::RowStamp::new("github", "1.2.3".to_string(), |_| None);
    let ledger = remote_ledger(&temp, &remote, cx).with_stamp(stamp);
    assert!(rebuild(
        &ledger,
        RUN,
        "2026-12-01T10:00:00Z",
        &limited_run()
    ));
    cx.run_until_parked();
    let mut lines: Vec<String> = remote
        .appended
        .lock()
        .unwrap()
        .iter()
        .map(|(_, entry)| entry.clone())
        .collect();
    assert!(lines.iter().any(|line| !line.starts_with("job/")));
    let mirrored = ledger.jobs(None).unwrap().remove(0);
    // The lines the ledger mirrored read back as its own job row.
    assert_eq!(crate::ledger::remote_jobs(&lines), vec![mirrored.clone()]);

    let mut newer = mirrored.clone();
    newer.cost_usd = 9.5;
    newer.ended = Some("2026-12-01T11:00:00Z".to_string());
    lines.push(job_line(&newer));
    let mut other = mirrored;
    other.run = "run-other".to_string();
    other.started = "2026-12-01T12:00:00Z".to_string();
    lines.push(job_line(&other));
    lines.push("not a row".to_string());
    assert_eq!(crate::ledger::remote_jobs(&lines), vec![other, newer]);
}

#[gpui::test]
async fn a_remote_job_row_an_older_bongos_wrote_without_system_parses(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let remote = Arc::new(FakeRemote::default());
    let ledger = remote_ledger(&temp, &remote, cx);
    assert!(rebuild(
        &ledger,
        RUN,
        "2026-12-01T10:00:00Z",
        &limited_run()
    ));
    cx.run_until_parked();
    let job = ledger.jobs(None).unwrap().remove(0);
    let mut value = Row::Job(job.clone()).to_value().unwrap();
    let table = value.as_table_mut().unwrap();
    for field in ["system", "runs_on", "bongos_version", "run_url"] {
        table.remove(field);
    }
    let line = format!("{} {value}", job_key(&job.run));
    assert!(!line.contains("system"), "{line}");
    let jobs = crate::ledger::remote_jobs(&[line]);
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].run, job.run);
    assert_eq!(jobs[0].system, "");
    assert_eq!(jobs[0].bongos_version, "");
    assert_eq!(jobs[0].outcome, job.outcome);
}

#[test]
fn exporters_registered_after_a_project_opened_are_in_its_next_export_list() {
    let temp = TempDir::new().unwrap();
    let (repo, _writer) = repo_with(&temp, "late-exporters", None);
    let hooks = Arc::new(bongos_project_repo::ProjectHooks::new());
    repo.use_hooks(hooks.clone());
    assert!(repo.exporters().is_empty());
    crate::decisions::DecisionsExporter::register(&hooks);
    crate::ledger::LedgerExporter::register(&hooks);
    let namespaces: Vec<String> = repo
        .exporters()
        .iter()
        .map(|exporter| exporter.namespace().to_string())
        .collect();
    assert_eq!(
        namespaces,
        vec![
            bongos_unattended_model::decisions::DECISIONS_NAMESPACE.to_string(),
            bongos_unattended_model::ledger::LEDGER_NAMESPACE.to_string(),
        ]
    );
}
