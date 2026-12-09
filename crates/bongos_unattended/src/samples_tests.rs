//! The sampler and the throughput offer on a fake clock: the sources are fakes and the clock is
//! the test executor's, moved by hand together with the sources' `now`, so nothing sleeps. Real
//! SQLite, each ledger in its own `TempDir`.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use bongos_engine_host::WriterParticipant as _;
use bongos_project_repo::StateExporter as _;
use bongos_unattended_model::ledger::{ExtraSample, SampleRow};
use bongos_unattended_model::secrets::SecretPatterns;
use bongos_workflow_model::record::replay;
use chrono::{DateTime, SecondsFormat, Utc};
use gpui::{App, BorrowAppContext as _, Task, TestAppContext};
use settings::SettingsStore;
use tempfile::TempDir;

use crate::ledger::{Ledger, Rebuild};
use crate::ledger_tests::{limited_run, location, now, run_toml, writer};
use crate::participant::{Asked, ProbeTarget, UnattendedParticipant, WaitProbes};
use crate::samples::{self, MachineReading, SampleSources};
use crate::unattended_settings::SamplerSetting;
use crate::wait_participant_tests::enable;
use crate::{ledger_modes, register_participant};

const PROJECT: &str = "project-1";
const MINUTE: Duration = Duration::from_secs(60);

struct Fake {
    now: Cell<DateTime<Utc>>,
    live: Cell<bool>,
    ledger: Ledger,
    table: RefCell<Option<String>>,
    definitions: RefCell<Vec<Option<String>>>,
    notices: RefCell<Vec<String>>,
}

impl SampleSources for Fake {
    fn now(&self) -> DateTime<Utc> {
        self.now.get()
    }

    fn machine(&self) -> MachineReading {
        MachineReading {
            load1: 1.5,
            mem_available: 4096,
            mem_pressure: 40.0,
            swap_used: 8,
            io_read: 100,
            io_write: 200,
        }
    }

    fn free_bytes(&self, _path: &Path) -> Option<u64> {
        Some(123)
    }

    fn ledger(&self, _project: &str, _cx: &App) -> Option<Ledger> {
        Some(self.ledger.clone())
    }

    fn locations(&self, _project: &str, _cx: &App) -> Vec<(String, PathBuf)> {
        vec![("work".to_string(), PathBuf::from("/work"))]
    }

    fn lanes_live(&self, _project: &str, _cx: &App) -> bool {
        self.live.get()
    }

    fn table_commit(&self, _project: &str, _cx: &App) -> Option<String> {
        self.table.borrow().clone()
    }

    fn definition_commits(&self, _project: &str, _cx: &App) -> Vec<Option<String>> {
        self.definitions.borrow().clone()
    }

    fn run_sampler(&self, sampler: &SamplerSetting, _cx: &mut App) -> Task<Option<String>> {
        Task::ready(Some(format!("out-{}", sampler.name)))
    }

    fn notify(&self, title: &str, body: &str, _cx: &mut App) {
        self.notices.borrow_mut().push(format!("{title}: {body}"));
    }
}

/// Probes whose only job is to start what the real ones start next to the sampler.
struct SamplingProbes;

impl WaitProbes for SamplingProbes {
    fn open_waits(&self, _project: &str, _cx: &mut App) -> Vec<ProbeTarget> {
        Vec::new()
    }

    fn watch(&self, project: &str, cx: &mut App) -> Option<Task<()>> {
        Some(samples::watch(project, cx))
    }

    fn recheck(
        &self,
        _project: &str,
        _target: &ProbeTarget,
        _asked: Asked,
        _cx: &mut App,
    ) -> Result<Task<()>, String> {
        Ok(Task::ready(()))
    }

    fn status(&self, _project: &str, _target: &ProbeTarget, _cx: &mut App) -> String {
        String::new()
    }
}

struct Bench {
    _temp: TempDir,
    fake: Rc<Fake>,
    participant: UnattendedParticipant,
}

fn bench(cx: &mut TestAppContext) -> Bench {
    enable(cx);
    let temp = TempDir::new().unwrap();
    let fake = Rc::new(Fake {
        now: Cell::new(now()),
        live: Cell::new(true),
        ledger: Ledger::new(writer(&location(&temp))),
        table: RefCell::default(),
        definitions: RefCell::default(),
        notices: RefCell::default(),
    });
    let participant = UnattendedParticipant::new(Rc::new(SamplingProbes), MINUTE);
    cx.update(|cx| {
        samples::install(fake.clone(), cx);
        register_participant(participant.clone(), cx);
        participant.started(PROJECT, cx);
    });
    cx.run_until_parked();
    Bench {
        _temp: temp,
        fake,
        participant,
    }
}

/// Moves the executor's clock and the sources' clock by `by` together.
fn advance(bench: &Bench, by: Duration, cx: &mut TestAppContext) {
    bench
        .fake
        .now
        .set(bench.fake.now.get() + chrono::Duration::from_std(by).unwrap());
    cx.executor().advance_clock(by);
    cx.run_until_parked();
}

fn sample_at(at: DateTime<Utc>) -> SampleRow {
    SampleRow {
        at: at.to_rfc3339_opts(SecondsFormat::Millis, true),
        load1: 0.5,
        mem_available: 1,
        mem_pressure: 1.0,
        swap_used: 0,
        free: Vec::new(),
        io_read: 0,
        io_write: 0,
        extra: Vec::new(),
    }
}

#[gpui::test]
async fn samples_are_written_every_sample_seconds_while_a_lane_is_live_and_none_when_stopped(
    cx: &mut TestAppContext,
) {
    let bench = bench(cx);
    for _ in 0..3 {
        advance(&bench, MINUTE, cx);
    }
    let rows = bench.fake.ledger.samples().unwrap();
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!((rows[0].load1, rows[0].mem_available), (1.5, 4096));
    assert_eq!(rows[0].free[0].location, "work");
    assert_eq!(rows[0].free[0].bytes, 123);

    bench.fake.live.set(false);
    for _ in 0..3 {
        advance(&bench, MINUTE, cx);
    }
    assert_eq!(bench.fake.ledger.samples().unwrap().len(), 3);

    bench.fake.live.set(true);
    advance(&bench, MINUTE, cx);
    assert_eq!(bench.fake.ledger.samples().unwrap().len(), 4);
}

#[gpui::test]
async fn the_sample_interval_follows_ledger_sample_seconds_and_a_drain_stops_the_sampler(
    cx: &mut TestAppContext,
) {
    let bench = bench(cx);
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let ledger = content
                    .unattended_runs
                    .get_or_insert_default()
                    .ledger
                    .get_or_insert_default();
                ledger.sample_seconds = Some(120);
            });
        });
    });
    // The first timer was set with 60 seconds; the next ones use 120.
    advance(&bench, MINUTE, cx);
    assert_eq!(bench.fake.ledger.samples().unwrap().len(), 1);
    advance(&bench, MINUTE, cx);
    assert_eq!(bench.fake.ledger.samples().unwrap().len(), 1);
    advance(&bench, MINUTE, cx);
    assert_eq!(bench.fake.ledger.samples().unwrap().len(), 2);

    let drained = cx.update(|cx| bench.participant.drain(PROJECT, cx));
    cx.run_until_parked();
    drop(drained);
    for _ in 0..4 {
        advance(&bench, MINUTE, cx);
    }
    assert_eq!(bench.fake.ledger.samples().unwrap().len(), 2);
}

#[gpui::test]
async fn sampler_scripts_add_their_first_line_to_each_sample(cx: &mut TestAppContext) {
    let bench = bench(cx);
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let ledger = content
                    .unattended_runs
                    .get_or_insert_default()
                    .ledger
                    .get_or_insert_default();
                ledger.samplers = Some(vec![settings::UnattendedSamplerContent {
                    name: "holders".to_string(),
                    run: "echo 3".to_string(),
                }]);
            });
        });
    });
    advance(&bench, MINUTE, cx);
    let rows = bench.fake.ledger.samples().unwrap();
    assert_eq!(
        rows[0].extra,
        vec![ExtraSample {
            name: "holders".to_string(),
            value: "out-holders".to_string()
        }]
    );
}

#[gpui::test]
async fn samples_older_than_the_retention_are_deleted_once_a_day(cx: &mut TestAppContext) {
    let bench = bench(cx);
    let ledger = &bench.fake.ledger;
    let day = chrono::Duration::days(1);
    ledger.write_sample(sample_at(now() - day * 40)).unwrap();
    ledger.write_sample(sample_at(now() - day * 10)).unwrap();
    bench.fake.live.set(false);
    // The first tick prunes: the 40-day-old row goes (the default retention is 30 days).
    advance(&bench, MINUTE, cx);
    assert_eq!(ledger.samples().unwrap().len(), 1);
    // Another old row stays until a day has passed since the last deletion.
    ledger.write_sample(sample_at(now() - day * 50)).unwrap();
    advance(&bench, MINUTE, cx);
    assert_eq!(ledger.samples().unwrap().len(), 2);
    advance(&bench, Duration::from_secs(24 * 3600), cx);
    let rows = ledger.samples().unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
}

#[gpui::test]
async fn the_offer_appears_once_thirty_minutes_after_a_restart_on_a_new_commit(
    cx: &mut TestAppContext,
) {
    let bench = bench(cx);
    *bench.fake.table.borrow_mut() = Some("table-1".to_string());
    // A restart on the new commit.
    let drained = cx.update(|cx| bench.participant.drain(PROJECT, cx));
    cx.run_until_parked();
    drop(drained);
    cx.update(|cx| bench.participant.started(PROJECT, cx));
    cx.run_until_parked();
    for _ in 0..29 {
        advance(&bench, MINUTE, cx);
    }
    assert!(bench.fake.notices.borrow().is_empty());
    advance(&bench, MINUTE, cx);
    assert_eq!(
        *bench.fake.notices.borrow(),
        vec!["Throughput report ready: ledger: throughput report".to_string()]
    );
    assert!(bench.fake.ledger.was_offered("table-1").unwrap());
    // Once: more time and another restart on the same commit offer nothing.
    for _ in 0..40 {
        advance(&bench, MINUTE, cx);
    }
    let drained = cx.update(|cx| bench.participant.drain(PROJECT, cx));
    cx.run_until_parked();
    drop(drained);
    cx.update(|cx| bench.participant.started(PROJECT, cx));
    for _ in 0..31 {
        advance(&bench, MINUTE, cx);
    }
    assert_eq!(bench.fake.notices.borrow().len(), 1);
    // Every lane taking a new job definition commit offers again, once.
    *bench.fake.definitions.borrow_mut() =
        vec![Some("def-2".to_string()), Some("def-2".to_string())];
    for _ in 0..31 {
        advance(&bench, MINUTE, cx);
    }
    assert_eq!(bench.fake.notices.borrow().len(), 2);
}

#[gpui::test]
async fn the_offer_waits_for_a_live_lane_and_runs_nothing(cx: &mut TestAppContext) {
    let bench = bench(cx);
    bench.fake.live.set(false);
    *bench.fake.table.borrow_mut() = Some("table-2".to_string());
    for _ in 0..40 {
        advance(&bench, MINUTE, cx);
    }
    assert!(bench.fake.notices.borrow().is_empty());
    assert!(!bench.fake.ledger.was_offered("table-2").unwrap());
}

#[gpui::test]
fn a_job_row_shows_its_task_goal_and_the_throughput_report_reads_the_ledger(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let location = location(&temp);
    {
        let ledger = Ledger::new(writer(&location));
        let events = limited_run();
        let logs = BTreeMap::new();
        ledger
            .rebuild_run(
                &run_toml(crate::ledger_tests::RUN, "2026-12-01T10:00:00Z"),
                &replay(&events),
                &events,
                &Rebuild {
                    now: now(),
                    patterns: &SecretPatterns::default(),
                    tier_order: &[],
                    policy_logs: &logs,
                    refusal_retention_days: 90,
                    task: Some(crate::ledger::TaskInfo {
                        goal: "LIMIT cart totals".to_string(),
                        work_kind: Some("limit".to_string()),
                    }),
                    graph_cannot_arrive: None,
                },
            )
            .unwrap();
        // No agent and no engine exist in this process: the report only reads rows.
        let report = ledger.throughput(None, &[], now()).unwrap();
        assert_eq!(report.finished, 0);
        ledger.write_sample(sample_at(now())).unwrap();
        let files = ledger
            .writer()
            .read(|read| crate::LedgerExporter.export(read))
            .unwrap();
        let summary = files
            .iter()
            .find(|(path, _)| path.as_unix_str().ends_with("samples-summary.tsv"))
            .expect("the samples are exported as a daily summary");
        assert!(summary.1.starts_with("2026-12-01\t1\t"), "{}", summary.1);
        assert!(!files.iter().any(|(_, text)| text.contains("mem_pressure")));
    }
    let reader = bongos_project_repo::StateStore::open_reader(&location).unwrap();
    let jobs = ledger_modes::run(&["jobs".to_string()], &reader, now()).unwrap();
    assert!(jobs.contains("LIMIT cart totals"), "{jobs}");
    let text = ledger_modes::run(&["throughput".to_string()], &reader, now()).unwrap();
    assert!(
        text.contains("Throughput") && text.contains("Routing"),
        "{text}"
    );
    let _ = cx;
}
