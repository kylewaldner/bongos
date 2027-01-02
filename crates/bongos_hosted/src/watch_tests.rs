use std::collections::BTreeMap;

use bongos_forge::{CallOptions, FakeForge, RepoRef};
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::healing::{StopFacts, StopFired, StopSource};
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
    WatchAlert,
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
    /// Why the declarations cannot be read.
    declarations_error: Option<String>,
    /// Every stop the project's triggers were fired for, in order, and why a firing fails.
    fired: Vec<StopFacts>,
    fire_error: Option<String>,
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
        match &self.declarations_error {
            Some(error) => Err(error.clone()),
            None => Ok(self.declarations.clone()),
        }
    }

    fn fire_stop_triggers(&mut self, facts: &StopFacts) -> Result<Vec<StopFired>, String> {
        if let Some(error) = &self.fire_error {
            return Err(error.clone());
        }
        self.fired.push(facts.clone());
        Ok(vec![StopFired {
            trigger: "page".into(),
            item: "alerts#1".into(),
            folded: false,
        }])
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

/// The pass record the pass writes after `report`, as `run_pass` keeps its sightings and keys.
fn carry(fake: &mut Fake, report: &SeamReport) {
    let previous = fake
        .records
        .get(&RecordKey::Hosted(PASS_RECORD.into()))
        .and_then(|stored| PassRecord::parse(&stored.body))
        .unwrap_or_default();
    let record = PassRecord {
        at: NOW,
        lanes_seen: report.lanes_seen.clone().unwrap_or(previous.lanes_seen),
        stops_fired: report.stops_fired.clone(),
        ..PassRecord::default()
    };
    fake.records.insert(
        RecordKey::Hosted(PASS_RECORD.into()),
        stored("pass-next", record.to_toml_string()),
    );
}

/// A fake with lane 1 silent for an hour under the overrun watcher: one hard line.
fn silent_fake() -> Fake {
    let mut fake = Fake {
        declarations: vec![declaration("overrun")],
        ..Fake::default()
    };
    put(&mut fake.records, 1, "6501", "lane-v", Some(&progress()));
    seen(&mut fake.records, 1, "lane-v", 3600);
    fake
}

const SILENT_ITEM: &str = "hosted-watch-overrun-6501-build";

#[test]
fn a_watcher_line_fires_once_while_it_lasts_and_again_when_it_returns() {
    for actions in [true, false] {
        let mut fake = silent_fake();
        let mut pass = Pass::new(false);
        pass.settings.switches.health_actions = actions;

        let first = pass.run(&mut fake);
        assert_eq!(first.watch_alerts.len(), 1, "{first:?}");
        let alert = &first.watch_alerts[0];
        assert_eq!(
            (
                alert.watcher.as_str(),
                alert.run.as_str(),
                alert.task.as_deref()
            ),
            ("overrun", "6501", Some("t1"))
        );
        assert!(alert.hard, "a silence is a hard test");
        assert_eq!(alert_id(&alert.key), SILENT_ITEM);
        assert!(alert.text.contains("overran by silence"));
        assert_eq!(fake.fired.len(), 1, "actions {actions}");
        let stop = &fake.fired[0];
        assert_eq!(stop.source, StopSource::Watcher("overrun".into()));
        assert_eq!(stop.run.as_deref(), Some("6501"));
        assert_eq!(stop.task.as_deref(), Some("t1"));
        assert_eq!(stop.reason, alert.key);
        assert_eq!(first.stops_fired, vec![alert.key.clone()]);
        assert!(says(&first, "trigger page pushed alerts#1"), "{first:?}");
        assert!(first.watch_complete());
        let key = alert.key.clone();

        // Two more passes over the same line: its key is kept and nothing fires again.
        carry(&mut fake, &first);
        for _ in 0..2 {
            let next = pass.run(&mut fake);
            assert_eq!(fake.fired.len(), 1, "actions {actions}: {next:?}");
            assert_eq!(next.stops_fired, vec![key.clone()]);
            carry(&mut fake, &next);
        }

        // The line clears (the lane is gone): its key is dropped.
        let lane = fake.records.remove(&lane_key(1)).unwrap();
        let gone = pass.run(&mut fake);
        assert!(gone.watch_alerts.is_empty());
        assert!(gone.stops_fired.is_empty(), "{gone:?}");
        carry(&mut fake, &gone);

        // It comes back: it fires again.
        fake.records.insert(lane_key(1), lane);
        seen(&mut fake.records, 1, "lane-v", 3600);
        let back = pass.run(&mut fake);
        assert_eq!(fake.fired.len(), 2, "actions {actions}: {back:?}");
        assert_eq!(back.stops_fired, vec![key]);
    }
}

#[test]
fn a_failed_firing_is_a_note_its_key_is_left_out_and_the_next_pass_fires_it() {
    let mut fake = silent_fake();
    fake.fire_error = Some("the alert queue cannot be reached".into());
    let pass = Pass::new(false);
    let first = pass.run(&mut fake);
    assert!(
        says(
            &first,
            "a halt or alert trigger did not fire (the alert queue cannot be reached)"
        ),
        "{first:?}"
    );
    assert_eq!(first.watch_alerts.len(), 1);
    assert!(first.stops_fired.is_empty());
    assert!(fake.fired.is_empty());
    carry(&mut fake, &first);

    fake.fire_error = None;
    let next = pass.run(&mut fake);
    assert_eq!(fake.fired.len(), 1, "{next:?}");
    assert_eq!(next.stops_fired, vec![next.watch_alerts[0].key.clone()]);
}

#[test]
fn unreadable_declarations_mark_the_step_incomplete_fire_nothing_and_keep_the_keys() {
    let mut fake = silent_fake();
    let record = PassRecord {
        stops_fired: vec!["overrun:6501:build".into(), "stall:6502".into()],
        ..PassRecord::parse(&fake.records[&RecordKey::Hosted(PASS_RECORD.into())].body).unwrap()
    };
    fake.records.insert(
        RecordKey::Hosted(PASS_RECORD.into()),
        stored("pass-v", record.to_toml_string()),
    );
    fake.declarations_error = Some("git failed".into());
    let report = Pass::new(false).run(&mut fake);
    assert!(report.watch_incomplete);
    assert!(!report.watch_complete());
    assert!(fake.fired.is_empty());
    assert!(report.watch_alerts.is_empty());
    assert_eq!(report.stops_fired, record.stops_fired);
    assert!(
        says(&report, "could not be read (git failed)"),
        "{report:?}"
    );
}

#[test]
fn report_only_fires_nothing() {
    let mut fake = silent_fake();
    let mut pass = Pass::new(true);
    pass.report_only = true;
    let report = pass.run(&mut fake);
    assert_eq!(report.watch_alerts.len(), 1, "{report:?}");
    assert!(fake.fired.is_empty());
    assert!(report.stops_fired.is_empty());
    assert!(report.watch_complete());
}

#[test]
fn a_line_whose_stop_heals_by_itself_fires_nothing() {
    let alert = |key: &str| WatchAlert {
        watcher: "stall".into(),
        run: "6501".into(),
        task: Some("t1".into()),
        key: key.into(),
        text: "stalled".into(),
        hard: false,
    };
    let mut fake = Fake::default();
    let mut notes = Vec::new();
    let fired = fire_alerts(
        &mut fake,
        &[alert("cancelled"), alert("stall:6501:build")],
        &[],
        true,
        &mut notes,
    );
    assert_eq!(fake.fired.len(), 1, "{notes:?}");
    assert_eq!(fake.fired[0].reason, "stall:6501:build");
    assert_eq!(fired, vec!["stall:6501:build".to_string()]);
}

#[test]
fn no_lanes_to_judge_is_complete_with_nothing_fired() {
    let mut fake = Fake {
        declarations: vec![declaration("overrun")],
        ..Fake::default()
    };
    let record = PassRecord {
        stops_fired: vec!["overrun:6501:build".into()],
        ..PassRecord::default()
    };
    fake.records.insert(
        RecordKey::Hosted(PASS_RECORD.into()),
        stored("pass-v", record.to_toml_string()),
    );
    let report = Pass::new(true).run(&mut fake);
    assert!(report.watch_complete());
    assert!(report.stops_fired.is_empty(), "the line is gone");
    assert!(fake.fired.is_empty());
}
