//! The estimate writer over synthetic ledger rows and an in-memory store. Every time is an offset
//! from an injected clock; nothing reads the system time, sleeps or touches a file.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use bongos_supervision_model::estimate::{
    Estimate, EstimateParams, EstimateSource, dismissed_key, estimate_key,
};
use bongos_supervision_model::snapshot::Timestamp;
use bongos_unattended_model::ledger::{JobOutcome, JobRow};
use bongos_workflow_model::record::Tokens;
use chrono::{DateTime, SecondsFormat, TimeZone as _, Utc};

use crate::core::heal_error::HealError;
use crate::core::heal_store::{HealOp, HealStore, json_of, json_value};
use crate::heal::estimate_writer::{
    EstimateWriter, JobHistory, history_of, lane_kind_of, read_entries,
};
use crate::router::router_store::SUPERVISION_NAMESPACE;

/// The clock of the tests: 2030 in Unix milliseconds, never compared with the system clock.
const NOW: Timestamp = 1_900_000_000_000;
const MIN: i64 = 60_000;

fn rfc3339(at: Timestamp) -> String {
    let time: DateTime<Utc> = Utc.timestamp_millis_opt(at).unwrap();
    time.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn row(run: &str, lane: Option<&str>, minutes: i64, ended_ago: i64) -> JobRow {
    JobRow {
        run: run.into(),
        lane: lane.map(str::to_string),
        workflow: "ship".into(),
        task: String::new(),
        subject: format!("task:{run}"),
        goal: String::new(),
        work_kind: None,
        started: rfc3339(NOW - (ended_ago + minutes) * MIN),
        ended: Some(rfc3339(NOW - ended_ago * MIN)),
        unattended: None,
        outcome: JobOutcome::Succeeded,
        failure: None,
        cost_usd: 0.0,
        turns: 0,
        tokens: Tokens::default(),
        minutes_active: 0.0,
        minutes_waiting: 0.0,
        prs: Vec::new(),
        heals: None,
        tier_max: None,
        model: None,
        verified: None,
        test_mode: false,
        system: String::new(),
        runs_on: String::new(),
        bongos_version: String::new(),
        run_url: String::new(),
    }
}

#[derive(Default)]
struct Store(Mutex<BTreeMap<(String, String), toml::Value>>);

impl HealStore for Store {
    fn scan(&self, namespace: &str, prefix: &str) -> Result<Vec<(String, toml::Value)>, HealError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|((ns, key), _)| ns == namespace && key.starts_with(prefix))
            .map(|((_, key), value)| (key.clone(), value.clone()))
            .collect())
    }

    fn commit(&self, ops: &[HealOp]) -> Result<(), HealError> {
        let mut rows = self.0.lock().unwrap();
        for op in ops {
            match op {
                HealOp::Put {
                    namespace,
                    key,
                    value,
                } => {
                    rows.insert((namespace.to_string(), key.clone()), value.clone());
                }
                HealOp::Delete { namespace, key } => {
                    rows.remove(&(namespace.to_string(), key.clone()));
                }
                HealOp::SetJobCommit { .. } => {}
            }
        }
        Ok(())
    }
}

struct Ledger(Vec<JobRow>);

impl JobHistory for Ledger {
    fn jobs(&self) -> Result<Vec<JobRow>, String> {
        Ok(self.0.clone())
    }
}

fn writer(store: &Arc<Store>, rows: Vec<JobRow>, enabled: bool) -> EstimateWriter {
    EstimateWriter::new(
        store.clone(),
        Arc::new(Ledger(rows)),
        Arc::new(EstimateParams::default),
        Arc::new(|| NOW),
        Arc::new(move || enabled),
    )
}

fn twelve() -> Vec<JobRow> {
    // Ten jobs of 100 minutes and two of 300 on `build` lanes.
    (0..12)
        .map(|n| {
            let minutes = if n < 10 { 100 } else { 300 };
            row(&format!("j{n}"), Some("build-1"), minutes, 10 + n)
        })
        .collect()
}

fn stored(store: &Store, run: &str) -> Option<Estimate> {
    let rows = store
        .scan(SUPERVISION_NAMESPACE, &estimate_key(run))
        .unwrap();
    let (_, value) = rows.first()?;
    Estimate::from_json(json_of(value)?).ok()
}

#[test]
fn a_started_job_gets_its_estimate_in_the_supervision_namespace() {
    let store = Arc::new(Store::default());
    let writer = writer(&store, twelve(), true);
    let written = writer.on_start("r-new", "ship", Some("build-2")).unwrap();
    let got = stored(&store, "r-new").expect("the row");
    assert_eq!(written, Some(got.clone()));
    assert_eq!(got.estimate, 100 * MIN);
    assert_eq!(got.margin, 200 * MIN);
    assert_eq!(got.source, EstimateSource::History { n: 12 });
    assert_eq!(got.at, NOW);
    // The snapshot's entries read the same rows.
    let entries = writer.entries().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].run, "r-new");
    assert_eq!(entries[0].margin, 200 * MIN);
}

#[test]
fn two_earlier_jobs_write_the_fallback() {
    let store = Arc::new(Store::default());
    let rows = twelve().into_iter().take(2).collect();
    let written = writer(&store, rows, true)
        .on_start("r-new", "ship", Some("build-1"))
        .unwrap()
        .unwrap();
    assert_eq!(written.source, EstimateSource::Fallback);
    assert_eq!(
        stored(&store, "r-new").unwrap().source,
        EstimateSource::Fallback
    );
}

#[test]
fn a_job_of_another_lane_kind_or_a_test_mode_job_is_not_history() {
    let store = Arc::new(Store::default());
    let mut rows: Vec<JobRow> = twelve();
    for job in rows.iter_mut().take(4) {
        job.test_mode = true;
    }
    for job in rows.iter_mut().skip(4).take(3) {
        job.lane = Some("docs-1".into());
    }
    let written = writer(&store, rows, true)
        .on_start("r-new", "ship", Some("build-2"))
        .unwrap()
        .unwrap();
    assert_eq!(written.source, EstimateSource::History { n: 5 });
}

#[test]
fn a_dismissed_run_counts_only_when_it_succeeded() {
    let store = Arc::new(Store::default());
    let mut rows = twelve().into_iter().take(3).collect::<Vec<_>>();
    let mut slow = row("slow", Some("build-1"), 900, 1);
    slow.outcome = JobOutcome::Failed;
    rows.push(slow);
    let source = writer(&store, rows.clone(), true);
    assert_eq!(
        source
            .on_start("a", "ship", Some("build-1"))
            .unwrap()
            .unwrap()
            .source,
        EstimateSource::History { n: 4 }
    );
    // Step 20c writes this row; the rule reads it.
    store
        .commit(&[HealOp::Put {
            namespace: SUPERVISION_NAMESPACE,
            key: dismissed_key("slow"),
            value: json_value("{}".into()),
        }])
        .unwrap();
    assert_eq!(
        source
            .on_start("b", "ship", Some("build-1"))
            .unwrap()
            .unwrap()
            .source,
        EstimateSource::History { n: 3 }
    );
    // The same run, when it succeeded, counts.
    let mut again = rows;
    again[3].outcome = JobOutcome::Succeeded;
    assert_eq!(
        writer(&store, again, true)
            .on_start("c", "ship", Some("build-1"))
            .unwrap()
            .unwrap()
            .source,
        EstimateSource::History { n: 4 }
    );
}

#[test]
fn nothing_is_written_while_supervision_is_off() {
    let store = Arc::new(Store::default());
    let off = writer(&store, twelve(), false);
    assert_eq!(off.on_start("r-new", "ship", Some("build-1")), Ok(None));
    assert!(read_entries(store.as_ref()).unwrap().is_empty());
}

#[test]
fn ledger_rows_become_history_jobs() {
    assert_eq!(lane_kind_of("build-2").as_deref(), Some("build"));
    assert_eq!(lane_kind_of("build"), None);
    let mut running = row("run", None, 5, 0);
    running.ended = None;
    let mut unreadable = row("bad", None, 5, 1);
    unreadable.started = "not a time".into();
    let jobs = history_of(&[row("a", Some("docs-3"), 5, 2), running, unreadable]);
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0].lane_kind.as_deref(), Some("docs"));
    assert_eq!(jobs[0].wall_ms(), Some(5 * MIN));
    assert!(jobs[0].succeeded);
    assert_eq!(jobs[1].ended, None);
}
