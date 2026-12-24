use std::collections::BTreeMap;

use bongos_forge::{CallOptions, FakeForge, RepoRef};
use bongos_hosted_model::HostedSettings;
use bongos_lanes_model::{
    NodeProgress, Progress, ProgressAttention, ProgressLifecycle, ProgressWait, UncountedWait,
};
use bongos_project_repo_model::authority::{EngineId, RecordKey};
use bongos_supervision_model::estimate::EstimateSource;
use bongos_supervision_model::pass::Thresholds;
use bongos_supervision_model::snapshot::EstimateEntry;
use bongos_supervision_model::watchers::{Declaration, parse};

use crate::dispatch::{
    DISPATCHER_ENGINE, LaneSeen, PASS_RECORD, PassRecord, Records, SeamInput, SeamReport, Stored,
};
use crate::watch::*;

/// The pass's clock, in unix seconds.
const NOW: u64 = 1_800_000_000;
const MIN: i64 = 60_000;
/// A time on a runner's clock, which is nothing like the reader's.
const RUNNER: i64 = 7_000_000_000_000;

fn engine(n: u32) -> String {
    format!("hosted-build-{n}")
}

fn lane_key(n: u32) -> RecordKey {
    RecordKey::Lane {
        engine: EngineId::new(engine(n)).unwrap(),
        lane: "build-1".into(),
    }
}

fn lane_name(n: u32) -> String {
    format!("{}/build-1", engine(n))
}

fn stored(version: &str, body: String) -> Stored {
    Stored {
        version: version.into(),
        body,
    }
}

/// A node on its first try that began `RUNNER`, with output a minute later.
fn running_node() -> NodeProgress {
    NodeProgress {
        key: "build".into(),
        attempt: Some(1),
        try_started_at: Some(RUNNER),
        last_output_at: Some(RUNNER + MIN),
        ..NodeProgress::default()
    }
}

/// A live run that did something at `RUNNER + MIN` (and nothing since, as far as the record
/// knows).
fn progress() -> Progress {
    Progress {
        lifecycle: ProgressLifecycle::Running,
        started_at: Some(RUNNER),
        progress_at: Some(RUNNER + MIN),
        last_event_at: Some(RUNNER + MIN),
        checked: true,
        nodes: vec![running_node()],
        ..Progress::default()
    }
}

fn waiting_progress() -> Progress {
    let mut progress = progress();
    progress.nodes[0].uncounted_wait = Some(UncountedWait {
        reason: "build".into(),
        count: Some(5),
        bound: Some(2),
    });
    progress
}

/// The records of hosted lane `n` working task `t<n>` in run `run`, its lane ref at `version`.
fn put(records: &mut Records, n: u32, run: &str, version: &str, progress: Option<&Progress>) {
    let mut lane = toml::Table::new();
    lane.insert("task".into(), format!("t{n}").into());
    lane.insert("runs_on".into(), "bongos-smoke".into());
    if let Some(progress) = progress {
        lane.insert("progress".into(), toml::Value::try_from(progress).unwrap());
    }
    records.insert(
        lane_key(n),
        stored(version, toml::to_string(&lane).unwrap()),
    );
    let mut run_table = toml::Table::new();
    run_table.insert("run_id".into(), run.into());
    run_table.insert("attempt".into(), 1.into());
    run_table.insert(
        "url".into(),
        format!("https://example.invalid/runs/{run}").into(),
    );
    let mut claim = toml::Table::new();
    claim.insert("engine".into(), engine(n).into());
    claim.insert("lane".into(), "build-1".into());
    claim.insert("state".into(), "active".into());
    claim.insert("run".into(), toml::Value::Table(run_table));
    records.insert(
        RecordKey::Task(format!("t{n}")),
        stored("task-v", toml::to_string(&claim).unwrap()),
    );
}

/// The pass record of an earlier pass that first saw lane `n` at `version`, `ago` seconds ago.
fn seen(records: &mut Records, n: u32, version: &str, ago: u64) {
    let record = PassRecord {
        at: NOW - ago,
        lanes_seen: vec![LaneSeen {
            lane: lane_name(n),
            version: version.into(),
            at: NOW - ago,
            ..LaneSeen::default()
        }],
        ..PassRecord::default()
    };
    records.insert(
        RecordKey::Hosted(PASS_RECORD.into()),
        stored("pass-v", record.to_toml_string()),
    );
}

fn declaration(name: &str) -> Declaration {
    parse(
        &format!("watchers/{name}.toml"),
        &format!("use = \"{name}\"\n"),
    )
    .unwrap()
}

#[derive(Default)]
struct Fake {
    records: Records,
    declarations: Vec<Declaration>,
    estimates: Vec<EstimateEntry>,
    thresholds: Option<Thresholds>,
    created: Vec<RecordKey>,
}

impl WatchSeams for Fake {
    fn read_fresh(&mut self, keys: &[RecordKey]) -> Result<Records, String> {
        Ok(keys
            .iter()
            .filter_map(|key| Some((key.clone(), self.records.get(key)?.clone())))
            .collect())
    }

    fn create(&mut self, key: &RecordKey, body: &str) -> Result<bool, String> {
        if self.records.contains_key(key) {
            return Ok(false);
        }
        self.records
            .insert(key.clone(), stored("w", body.to_string()));
        self.created.push(key.clone());
        Ok(true)
    }

    fn project(&self) -> String {
        "project-1".into()
    }

    fn declarations(&mut self) -> Result<Vec<Declaration>, String> {
        Ok(self.declarations.clone())
    }

    fn estimates(&mut self, _runs: &[String]) -> Vec<EstimateEntry> {
        self.estimates.clone()
    }

    fn thresholds(&self) -> Thresholds {
        self.thresholds.clone().unwrap_or_default()
    }
}

struct Pass {
    forge: std::sync::Arc<FakeForge>,
    settings: HostedSettings,
    repo: RepoRef,
    call: CallOptions,
    report_only: bool,
}

impl Pass {
    fn new(cancel: bool) -> Self {
        let forge = FakeForge::new();
        forge.default_run_cancel(Ok(()));
        let mut settings = HostedSettings::default();
        settings.switches.health_actions = true;
        settings.switches.cancel = cancel;
        Self {
            forge,
            settings,
            repo: RepoRef::parse("owner/project").unwrap(),
            call: CallOptions::default(),
            report_only: false,
        }
    }

    fn run(&self, fake: &mut Fake) -> SeamReport {
        let records = fake.records.clone();
        let input = SeamInput {
            records: &records,
            settings: &self.settings,
            report_only: self.report_only,
            now: NOW,
            engine: DISPATCHER_ENGINE,
            forge: &*self.forge,
            repo: &self.repo,
            call: &self.call,
            runs: None,
            kinds: &[],
        };
        watch(fake, &input)
    }

    fn cancels(&self) -> Vec<Vec<String>> {
        self.forge
            .calls()
            .into_iter()
            .filter(|call| call.method == "run_cancel")
            .map(|call| call.args)
            .collect()
    }
}

fn says(report: &SeamReport, text: &str) -> bool {
    report.notes.iter().any(|line| line.contains(text))
}

fn cancel_key(run: &str) -> RecordKey {
    RecordKey::Hosted(format!("cancel-{run}"))
}

#[test]
fn a_lane_silent_past_the_bound_raises_a_silence_line() {
    let mut fake = Fake {
        declarations: vec![declaration("overrun")],
        ..Fake::default()
    };
    put(&mut fake.records, 1, "6501", "lane-v", Some(&progress()));
    // This reader first saw the record an hour ago and it has not changed since.
    seen(&mut fake.records, 1, "lane-v", 3600);
    let pass = Pass::new(false);
    let report = pass.run(&mut fake);
    assert!(says(&report, "overran by silence"), "{report:?}");
    assert!(says(&report, "run 6501 node build"), "{report:?}");
    assert!(report.canceled.is_empty());
    assert!(pass.cancels().is_empty());
    // The line is one inbox item, and the first sightings are kept for the next pass.
    assert_eq!(
        fake.created,
        vec![RecordKey::Inbox("hosted-watch-overrun-6501-build".into())]
    );
    let kept = report.lanes_seen.unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].at, NOW - 3600);
    // A pass that finds the item there writes nothing more.
    let again = pass.run(&mut fake);
    assert!(says(&again, "overran by silence"));
    assert_eq!(fake.created.len(), 1);
}

#[test]
fn a_lane_past_its_deadline_with_output_raises_an_overrun_line_and_no_cancel() {
    let mut fake = Fake {
        declarations: vec![declaration("overrun")],
        ..Fake::default()
    };
    // The record changed a minute ago (a newer agent event), but its progress_at did not move
    // since the commit this reader saw three hours ago.
    let mut changed = progress();
    changed.progress_at = Some(RUNNER + MIN);
    changed.last_event_at = Some(RUNNER + MIN + 180 * MIN);
    changed.nodes[0].last_output_at = Some(RUNNER + MIN + 180 * MIN);
    put(&mut fake.records, 1, "6501", "lane-new", Some(&changed));
    let record = PassRecord {
        lanes_seen: vec![LaneSeen {
            lane: lane_name(1),
            version: "lane-old".into(),
            at: NOW - 3 * 3600,
            progress_at: Some(RUNNER + MIN),
            progress_seen: Some((NOW as i64 - 3 * 3600) * 1000),
        }],
        ..PassRecord::default()
    };
    fake.records.insert(
        RecordKey::Hosted(PASS_RECORD.into()),
        stored("pass-v", record.to_toml_string()),
    );
    fake.estimates = vec![EstimateEntry {
        run: "6501".into(),
        estimate: 30 * MIN,
        margin: 10 * MIN,
        source: EstimateSource::History { n: 5 },
        at: RUNNER,
    }];
    let pass = Pass::new(true);
    let report = pass.run(&mut fake);
    assert!(says(&report, "is past its limit"), "{report:?}");
    assert!(!says(&report, "silence"), "{report:?}");
    assert!(report.canceled.is_empty());
    assert!(pass.cancels().is_empty());
    assert!(!fake.records.contains_key(&cancel_key("6501")));
}

#[test]
fn a_run_waiting_on_a_gate_a_heal_run_and_a_test_mode_run_are_not_judged() {
    let silent = |edit: &dyn Fn(&mut Progress)| {
        let mut progress = waiting_progress();
        edit(&mut progress);
        progress
    };
    let cases: Vec<(&str, Progress)> = vec![
        (
            "gate",
            silent(&|progress| {
                progress.attention = ProgressAttention::Waiting;
                progress.nodes[0].waiting = ProgressWait::Gate;
            }),
        ),
        (
            "heal",
            silent(&|progress| progress.started_by = "healer".into()),
        ),
        ("test mode", silent(&|progress| progress.test_mode = true)),
    ];
    for (what, progress) in cases {
        let mut fake = Fake {
            declarations: vec![declaration("stall"), declaration("overrun")],
            ..Fake::default()
        };
        put(&mut fake.records, 1, "6501", "lane-v", Some(&progress));
        seen(&mut fake.records, 1, "lane-v", 3 * 3600);
        let pass = Pass::new(true);
        let report = pass.run(&mut fake);
        assert!(report.notes.is_empty(), "{what}: {report:?}");
        assert!(report.canceled.is_empty(), "{what}");
        assert!(pass.cancels().is_empty(), "{what}");
        assert!(fake.created.is_empty(), "{what}");
    }
    // The same record, judged: a plain run with the wait is canceled.
    let mut fake = Fake {
        declarations: vec![declaration("overrun")],
        ..Fake::default()
    };
    put(
        &mut fake.records,
        1,
        "6501",
        "lane-v",
        Some(&waiting_progress()),
    );
    let pass = Pass::new(true);
    let report = pass.run(&mut fake);
    assert!(says(&report, "overran by wait"), "{report:?}");
}

#[test]
fn a_hard_wait_test_cancels_exactly_one_of_two_candidates() {
    let mut fake = Fake {
        declarations: vec![declaration("overrun")],
        ..Fake::default()
    };
    put(
        &mut fake.records,
        1,
        "6501",
        "lane-1",
        Some(&waiting_progress()),
    );
    put(
        &mut fake.records,
        2,
        "6502",
        "lane-2",
        Some(&waiting_progress()),
    );
    let pass = Pass::new(true);
    let report = pass.run(&mut fake);
    assert!(
        says(&report, "run 6501 node build overran by wait"),
        "{report:?}"
    );
    assert!(
        says(&report, "run 6502 node build overran by wait"),
        "{report:?}"
    );
    assert_eq!(report.canceled.len(), 1, "{report:?}");
    assert_eq!(
        pass.cancels(),
        vec![vec!["owner/project".to_string(), "6501".to_string()]]
    );
    assert!(fake.records.contains_key(&cancel_key("6501")));
    assert!(!fake.records.contains_key(&cancel_key("6502")));
    // The next pass, with the first run's cancel record still there, takes the other one.
    let next = pass.run(&mut fake);
    assert_eq!(next.canceled.len(), 1, "{next:?}");
    assert_eq!(pass.cancels().len(), 2);
}

#[test]
fn with_cancel_off_nothing_is_canceled() {
    let mut fake = Fake {
        declarations: vec![declaration("overrun")],
        ..Fake::default()
    };
    put(
        &mut fake.records,
        1,
        "6501",
        "lane-1",
        Some(&waiting_progress()),
    );
    put(
        &mut fake.records,
        2,
        "6502",
        "lane-2",
        Some(&waiting_progress()),
    );
    let pass = Pass::new(false);
    let report = pass.run(&mut fake);
    assert!(says(&report, "overran by wait"), "{report:?}");
    assert!(report.canceled.is_empty());
    assert!(pass.cancels().is_empty());
    assert!(!fake.records.contains_key(&cancel_key("6501")));
    assert!(!fake.records.contains_key(&cancel_key("6502")));
}

#[test]
fn report_only_cancels_and_writes_nothing() {
    let mut fake = Fake {
        declarations: vec![declaration("overrun")],
        ..Fake::default()
    };
    put(
        &mut fake.records,
        1,
        "6501",
        "lane-1",
        Some(&waiting_progress()),
    );
    let mut pass = Pass::new(true);
    pass.report_only = true;
    let report = pass.run(&mut fake);
    assert!(says(&report, "overran by wait"), "{report:?}");
    assert!(says(&report, "would cancel run 6501"), "{report:?}");
    assert!(pass.cancels().is_empty());
    assert!(fake.created.is_empty());
}

#[test]
fn a_record_first_seen_less_than_the_stale_bound_ago_is_never_judged_silent() {
    // A silence bound of one minute: the record is far past it by the runner's own times.
    let thresholds = Thresholds {
        overrun_silence_minutes: 1,
        stall_minutes: 1,
        ..Thresholds::default()
    };
    for (ago, judged) in [(5 * 60, false), (20 * 60, true)] {
        for declarations in [vec![declaration("overrun")], vec![declaration("stall")]] {
            let mut fake = Fake {
                declarations: declarations.clone(),
                thresholds: Some(thresholds.clone()),
                ..Fake::default()
            };
            put(&mut fake.records, 1, "6501", "lane-v", Some(&progress()));
            seen(&mut fake.records, 1, "lane-v", ago);
            let pass = Pass::new(false);
            let report = pass.run(&mut fake);
            assert_eq!(
                !report.notes.is_empty(),
                judged,
                "first seen {ago} s ago: {report:?}"
            );
            assert!(pass.cancels().is_empty());
        }
    }
}

#[test]
fn a_claim_with_no_progress_and_a_missing_time_limit_are_tolerated() {
    let mut records = Records::new();
    put(&mut records, 1, "6501", "lane-1", None);
    assert!(lanes_of(&records).is_empty());
    put(&mut records, 2, "6502", "lane-2", Some(&progress()));
    let lanes = lanes_of(&records);
    assert_eq!(lanes.len(), 1);
    assert_eq!(lanes[0].run, "6502");
    assert_eq!(lanes[0].kind, "build");
    let hosted = snapshot_from_hosted(&lanes, &[], &[], NOW, 15);
    let run = &hosted.snapshot.runs[0];
    assert_eq!(run.time_limit_at, None);
    assert!(!run.overrun_dismissed);
    // The newest time of the record is the time it was first seen; the gaps are kept.
    assert_eq!(run.last_event_at, Some(NOW as i64 * 1000));
    assert_eq!(run.started_at, Some(NOW as i64 * 1000 - MIN));
    assert_eq!(hosted.seen.len(), 1);
    assert_eq!(hosted.seen[0].at, NOW);
    assert!(hosted.fresh.contains("6502"));
    // The first sightings are pruned to the refs that are there.
    let gone = LaneSeen {
        lane: lane_name(9),
        version: "x".into(),
        at: 1,
        ..LaneSeen::default()
    };
    let hosted = snapshot_from_hosted(&lanes, &[], &[gone], NOW, 15);
    assert_eq!(hosted.seen.len(), 1);
    let by_lane: BTreeMap<_, _> = hosted.seen.iter().map(|s| (s.lane.clone(), s.at)).collect();
    assert_eq!(by_lane[&lane_name(2)], NOW);
}
