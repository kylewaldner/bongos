use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_forge::{CallOptions, FakeForge, FileContent, ForgeError, RepoRef, RunInfo};
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::dispatch::{Hold, WorkItem};
use bongos_hosted_model::generate::{HASH_MARKER, content_hash};
use bongos_project_repo_model::authority::RecordKey;

use crate::dispatch::*;

const NOW: u64 = 1_800_000_000;
const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A shared state in memory whose swap notes how many dispatch calls the forge had seen.
pub(crate) struct FakeStore {
    pub(crate) records: RefCell<Records>,
    pub(crate) listed: Vec<String>,
    pub(crate) forge: Arc<FakeForge>,
    pub(crate) swaps: RefCell<Vec<(Vec<PassWrite>, usize)>>,
    pub(crate) reads: RefCell<u32>,
    pub(crate) fail_read: bool,
    /// Bumps the pass record's version just before a swap, as a concurrent caller would.
    pub(crate) stale_swap: bool,
    /// A swap that writes a key whose name contains this fails.
    pub(crate) fail_swap_containing: Option<String>,
    pub(crate) fail_delete: bool,
}

impl FakeStore {
    pub(crate) fn new(forge: &Arc<FakeForge>) -> Self {
        Self {
            records: RefCell::new(Records::new()),
            listed: Vec::new(),
            forge: forge.clone(),
            swaps: RefCell::new(Vec::new()),
            reads: RefCell::new(0),
            fail_read: false,
            stale_swap: false,
            fail_swap_containing: None,
            fail_delete: false,
        }
    }

    pub(crate) fn put(&self, key: RecordKey, body: &str) {
        let mut records = self.records.borrow_mut();
        let version = format!("v{}", records.len() + 1);
        records.insert(
            key,
            Stored {
                version,
                body: body.to_string(),
            },
        );
    }

    pub(crate) fn pass_record(&self) -> Option<PassRecord> {
        self.records
            .borrow()
            .get(&RecordKey::Hosted(PASS_RECORD.into()))
            .and_then(|stored| PassRecord::parse(&stored.body))
    }
}

pub(crate) fn dispatch_calls(forge: &FakeForge) -> Vec<Vec<String>> {
    forge
        .calls()
        .into_iter()
        .filter(|call| call.method == "workflow_dispatch")
        .map(|call| call.args)
        .collect()
}

impl PassStore for FakeStore {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        *self.reads.borrow_mut() += 1;
        if self.fail_read {
            return Err("the remote cannot be reached".into());
        }
        let records = self.records.borrow();
        Ok(keys
            .iter()
            .filter_map(|key| Some((key.clone(), records.get(key)?.clone())))
            .collect())
    }

    fn list_hosted(&self) -> Result<Vec<String>, String> {
        Ok(self.listed.clone())
    }

    fn delete(&self, keys: Vec<(RecordKey, String)>) -> Result<(), String> {
        if self.fail_delete {
            return Err("the remote cannot be reached".into());
        }
        let mut records = self.records.borrow_mut();
        for (key, version) in &keys {
            if records.get(key).map(|stored| &stored.version) != Some(version) {
                return Err("contention".into());
            }
        }
        for (key, _) in keys {
            records.remove(&key);
        }
        Ok(())
    }

    fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String> {
        if let Some(part) = &self.fail_swap_containing
            && writes
                .iter()
                .any(|write| format!("{:?}", write.key).contains(part.as_str()))
        {
            return Err("the remote cannot be reached".into());
        }
        let mut records = self.records.borrow_mut();
        if self.stale_swap
            && let Some(stored) = records.get_mut(&RecordKey::Hosted(PASS_RECORD.into()))
        {
            stored.version = "other".into();
        }
        for write in &writes {
            let current = records.get(&write.key).map(|stored| stored.version.clone());
            if current != write.expected {
                return Err("contention".into());
            }
        }
        for write in &writes {
            let version = format!("w{}", self.swaps.borrow().len() + 1);
            records.insert(
                write.key.clone(),
                Stored {
                    version,
                    body: write.body.clone(),
                },
            );
        }
        self.swaps
            .borrow_mut()
            .push((writes, dispatch_calls(&self.forge).len()));
        Ok(())
    }
}

pub(crate) fn settings(kinds: &[(&str, u32)], dispatch: bool) -> HostedSettings {
    let mut settings = HostedSettings::default();
    settings.switches.dispatch = dispatch;
    for (kind, cap) in kinds {
        settings.caps.kinds.insert(kind.to_string(), *cap);
    }
    settings
}

pub(crate) fn options(settings: HostedSettings, kinds: &[&str]) -> PassOptions {
    PassOptions {
        engine: DISPATCHER_ENGINE.into(),
        report_only: false,
        now: NOW,
        settings,
        kinds: kinds.iter().map(|k| k.to_string()).collect(),
        task_ids: vec!["t1".into(), "t2".into()],
        repo: RepoRef::parse("owner/project").unwrap(),
        git_ref: "main".into(),
        call: CallOptions::default(),
        queues: Vec::new(),
        budget: false,
    }
}

/// A forge whose listings are empty, whose files carry the verified hash and whose dispatches
/// succeed.
pub(crate) fn forge() -> Arc<FakeForge> {
    let forge = FakeForge::new();
    forge.default_runs_list(Ok(Vec::new()));
    forge.default_workflow_dispatch(Ok(()));
    forge.default_file_view(Ok(FileContent {
        text: served(),
        sha: "s".into(),
    }));
    forge
}

/// The text the forge serves for every verified file.
pub(crate) fn served() -> String {
    format!("# generated\n{HASH_MARKER}{HASH}\nname: x\n")
}

/// A store with a passed verify of every file the pass uses (with the default `caps.fan_out`).
pub(crate) fn verified_store(forge: &Arc<FakeForge>, kinds: &[&str]) -> FakeStore {
    let store = FakeStore::new(forge);
    let kinds: Vec<String> = kinds.iter().map(|k| k.to_string()).collect();
    let fan_out = HostedSettings::default().caps.fan_out;
    let record = VerifyRecord {
        nonce: "n".into(),
        passed: true,
        checks: Vec::new(),
        hashes: verify_paths(&kinds, fan_out)
            .into_iter()
            .map(|path| (path, HASH.to_string()))
            .collect(),
        contents: verify_paths(&kinds, fan_out)
            .into_iter()
            .map(|path| (path, content_hash(&served())))
            .collect(),
    };
    store.put(
        RecordKey::Hosted(VERIFY_RECORD.into()),
        &toml::to_string(&record).unwrap(),
    );
    store
}

pub(crate) fn ready(
    per_kind: &[(&str, usize)],
) -> impl Fn(&Records) -> BTreeMap<String, Vec<WorkItem>> {
    let map: BTreeMap<String, Vec<WorkItem>> = per_kind
        .iter()
        .map(|(kind, n)| (kind.to_string(), vec![WorkItem::default(); *n]))
        .collect();
    move |_| map.clone()
}

pub(crate) fn run(name: &str, status: &str) -> RunInfo {
    RunInfo {
        id: 1,
        status: status.into(),
        conclusion: None,
        attempt: 1,
        workflow: "w".into(),
        url: "u".into(),
        created_at: "2027-01-15T08:00:00Z".into(),
        name: name.into(),
    }
}

pub(crate) fn pass(
    store: &FakeStore,
    forge: &FakeForge,
    explain: &Explain,
    options: &PassOptions,
) -> Result<PassReport, PassError> {
    run_pass(store, forge, &mut EmptySeams, explain, options)
}

#[test]
fn dispatch_pass_starts_what_the_plan_says_with_slot_inputs() {
    let forge = forge();
    let store = verified_store(&forge, &["build", "docs"]);
    let opts = options(
        settings(&[("build", 2), ("docs", 1)], true),
        &["build", "docs"],
    );
    let report = pass(&store, &forge, &ready(&[("build", 5), ("docs", 1)]), &opts).unwrap();
    let starts: Vec<(String, u32)> = report
        .started
        .iter()
        .map(|s| (s.kind.clone(), s.slot))
        .collect();
    assert_eq!(
        starts,
        [("build".into(), 1), ("build".into(), 2), ("docs".into(), 1)]
    );
    let calls = dispatch_calls(&forge);
    assert_eq!(
        calls[..3],
        [
            vec!["owner/project", "bongos-lane-build.yml", "main", "slot=1"],
            vec!["owner/project", "bongos-lane-build.yml", "main", "slot=2"],
            vec!["owner/project", "bongos-lane-docs.yml", "main", "slot=1"],
        ]
        .map(|call| call.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    );
    assert!(
        report
            .text()
            .contains("build slot 2 (bongos-lane-build.yml): started")
    );
}

#[test]
fn dispatch_pass_record_is_written_once_by_swap_before_any_dispatch() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let opts = options(settings(&[("build", 2)], true), &["build"]);
    pass(&store, &forge, &ready(&[("build", 2)]), &opts).unwrap();
    let swaps = store.swaps.borrow();
    assert_eq!(swaps.len(), 1);
    let (writes, dispatches_before) = &swaps[0];
    assert_eq!(
        *dispatches_before, 0,
        "the record precedes every dispatch call"
    );
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].key, RecordKey::Hosted(PASS_RECORD.into()));
    assert_eq!(writes[0].expected, None);
    let record = store.pass_record().unwrap();
    assert_eq!(record.at, NOW);
    assert_eq!(record.started.len(), 2);
    assert_eq!(record.pending.len(), 2);
    // Two lane starts and the timer.
    assert_eq!(dispatch_calls(&forge).len(), 3);
}

#[test]
fn dispatch_report_calls_no_dispatch_and_writes_nothing() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let mut opts = options(settings(&[("build", 1)], true), &["build"]);
    opts.report_only = true;
    let report = pass(&store, &forge, &ready(&[("build", 1)]), &opts).unwrap();
    assert!(dispatch_calls(&forge).is_empty());
    assert!(store.swaps.borrow().is_empty());
    assert_eq!(report.plan.held, Some(Hold::ReportOnly));
    assert_eq!(report.timer, TimerOutcome::WouldStart);
    assert!(report.text().contains("--report"), "{}", report.text());
    assert!(
        report
            .text()
            .contains("build slot 1 (bongos-lane-build.yml): would start"),
        "{}",
        report.text()
    );
}

#[test]
fn dispatch_off_calls_no_dispatch_and_says_why() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let opts = options(settings(&[("build", 1)], false), &["build"]);
    let report = pass(&store, &forge, &ready(&[("build", 1)]), &opts).unwrap();
    assert!(dispatch_calls(&forge).is_empty());
    assert_eq!(report.plan.held, Some(Hold::DispatchOff));
    assert_eq!(report.timer, TimerOutcome::NotNeeded);
    assert!(report.text().contains("dispatch is off"));
    let record = store.pass_record().unwrap();
    assert!(record.started.is_empty());
    assert!(record.skipped.iter().any(|s| s.contains("dispatch is off")));
}

#[test]
fn dispatch_verify_paths_include_the_fan_file_with_a_fan_cap() {
    let fan = ".github/workflows/bongos-fan.yml".to_string();
    let kinds = vec!["build".to_string()];
    let paths = verify_paths(&kinds, 4);
    assert_eq!(paths.last(), Some(&fan));
    assert_eq!(paths.iter().filter(|path| **path == fan).count(), 1);
    assert!(!verify_paths(&kinds, 0).contains(&fan));
    // No hosted kind: no fan file, whatever the cap.
    assert!(!verify_paths(&[], 4).contains(&fan));
}

#[test]
fn dispatch_verify_paths_for_holds_the_warm_file_only_when_asked() {
    let warm = ".github/workflows/bongos-warm.yml".to_string();
    let kinds = vec!["build".to_string()];
    for fan_out in [0, 4] {
        let with = verify_paths_for(&kinds, fan_out, true);
        assert_eq!(with.last(), Some(&warm));
        assert_eq!(with.iter().filter(|path| **path == warm).count(), 1);
        assert!(!verify_paths_for(&kinds, fan_out, false).contains(&warm));
        assert!(!verify_paths(&kinds, fan_out).contains(&warm));
        assert_eq!(
            verify_paths(&kinds, fan_out),
            verify_paths_for(&kinds, fan_out, false)
        );
    }
}

#[test]
fn dispatch_an_unverified_fan_file_starts_nothing() {
    let forge = forge();
    let store = FakeStore::new(&forge);
    // A record of every file but the fan file.
    let paths: Vec<String> = verify_paths(&["build".to_string()], 0);
    let record = VerifyRecord {
        nonce: "n".into(),
        passed: true,
        checks: Vec::new(),
        hashes: paths
            .iter()
            .map(|path| (path.clone(), HASH.to_string()))
            .collect(),
        contents: paths
            .iter()
            .map(|path| (path.clone(), content_hash(&served())))
            .collect(),
    };
    store.put(
        RecordKey::Hosted(VERIFY_RECORD.into()),
        &toml::to_string(&record).unwrap(),
    );
    let opts = options(settings(&[("build", 1)], true), &["build"]);
    let report = pass(&store, &forge, &ready(&[("build", 1)]), &opts).unwrap();
    assert_eq!(report.plan.held, Some(Hold::VerifyNotPassed));
    assert!(
        report.text().contains("bongos-fan.yml was not verified"),
        "{}",
        report.text()
    );
}

#[test]
fn dispatch_without_a_matching_verify_starts_nothing() {
    let forge = forge();
    forge.push_file_view(Ok(FileContent {
        text: "name: edited\n".into(),
        sha: "s".into(),
    }));
    let store = verified_store(&forge, &["build"]);
    let opts = options(settings(&[("build", 1)], true), &["build"]);
    let report = pass(&store, &forge, &ready(&[("build", 1)]), &opts).unwrap();
    assert_eq!(report.plan.held, Some(Hold::VerifyNotPassed));
    assert!(report.text().contains("changed since it was verified"));
    // Only the timer is started: the chain does not wait for a verify.
    assert_eq!(
        dispatch_calls(&forge),
        [vec![
            "owner/project".to_string(),
            TIMER_WORKFLOW.to_string(),
            "main".to_string()
        ]]
    );
}

#[test]
fn dispatch_a_failed_dispatch_is_recorded_and_the_rest_continue() {
    let forge = forge();
    forge.push_workflow_dispatch(Err(ForgeError::Other("boom".into())));
    let store = verified_store(&forge, &["build"]);
    let opts = options(settings(&[("build", 3)], true), &["build"]);
    let report = pass(&store, &forge, &ready(&[("build", 3)]), &opts).unwrap();
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.failed[0].0.slot, 1);
    assert!(report.failed[0].1.contains("boom"));
    let slots: Vec<u32> = report.started.iter().map(|s| s.slot).collect();
    assert_eq!(slots, [2, 3]);
    assert_eq!(report.timer, TimerOutcome::Started);
    assert!(
        report
            .text()
            .contains("build slot 1 (bongos-lane-build.yml): failed: boom")
    );
    // The failed start stays pending in the record: an over-count until the grace ends.
    assert_eq!(store.pass_record().unwrap().pending.len(), 3);
}

#[test]
fn dispatch_two_passes_in_a_row_do_not_start_the_same_slot_twice() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let mut opts = options(settings(&[("build", 2)], true), &["build"]);
    let explain = ready(&[("build", 1)]);
    let first = pass(&store, &forge, &explain, &opts).unwrap();
    assert_eq!(first.started.len(), 1);
    // A minute later the started run is not listed yet: it is pending, the slot is not reused,
    // and the one ready task is not given a second job.
    opts.now = NOW + 60;
    let second = pass(&store, &forge, &explain, &opts).unwrap();
    assert!(second.started.is_empty(), "{second:?}");
    let lane_dispatches = dispatch_calls(&forge)
        .into_iter()
        .filter(|call| call[1] != TIMER_WORKFLOW)
        .count();
    assert_eq!(lane_dispatches, 1);
    // The second record carries the first pass's start, read at the version written.
    let swaps = store.swaps.borrow();
    assert_eq!(swaps.len(), 2);
    assert_eq!(swaps[1].0[0].expected.as_deref(), Some("w1"));
    assert_eq!(store.pass_record().unwrap().pending.len(), 1);
    // Nor is the timer started twice while its run is pending.
    let timers = dispatch_calls(&forge)
        .into_iter()
        .filter(|call| call[1] == TIMER_WORKFLOW)
        .count();
    assert_eq!(timers, 1);
}

fn lane_dispatches(forge: &FakeForge) -> usize {
    dispatch_calls(forge)
        .into_iter()
        .filter(|call| call[1] != TIMER_WORKFLOW)
        .count()
}

#[test]
fn dispatch_an_older_completed_run_of_the_slot_does_not_clear_its_pending_start() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let mut opts = options(settings(&[("build", 1)], true), &["build"]);
    let explain = ready(&[("build", 1)]);
    // An earlier job of slot 1 finished an hour ago and is still listed.
    let mut old = run("bongos build-1", "completed");
    old.created_at = "2027-01-15T07:00:00Z".into();
    forge.default_runs_list(Ok(vec![old]));
    assert_eq!(
        pass(&store, &forge, &explain, &opts).unwrap().started.len(),
        1
    );
    opts.now = NOW + 60;
    let second = pass(&store, &forge, &explain, &opts).unwrap();
    assert!(second.started.is_empty(), "{second:?}");
    assert_eq!(lane_dispatches(&forge), 1);
    assert_eq!(store.pass_record().unwrap().pending.len(), 1);
}

#[test]
fn dispatch_a_run_created_after_the_start_clears_its_pending_start() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let mut opts = options(settings(&[("build", 1)], true), &["build"]);
    let explain = ready(&[("build", 1)]);
    pass(&store, &forge, &explain, &opts).unwrap();
    let mut fresh = run("bongos build-1", "in_progress");
    fresh.created_at = "2027-01-15T08:00:30Z".into();
    forge.default_runs_list(Ok(vec![fresh]));
    opts.now = NOW + 60;
    pass(&store, &forge, &explain, &opts).unwrap();
    assert!(store.pass_record().unwrap().pending.is_empty());
}

#[test]
fn dispatch_a_stale_record_swap_dispatches_nothing_and_ends_the_pass() {
    let forge = forge();
    let mut store = verified_store(&forge, &["build"]);
    store.put(RecordKey::Hosted(PASS_RECORD.into()), "at = 1\n");
    let opts = options(settings(&[("build", 1)], true), &["build"]);
    let explain = ready(&[("build", 1)]);
    // Another caller wrote the pass record between this pass's read and its swap.
    store.stale_swap = true;
    let result = pass(&store, &forge, &explain, &opts);
    assert!(matches!(result, Err(PassError::State(_))), "{result:?}");
    assert!(dispatch_calls(&forge).is_empty());
    assert!(store.swaps.borrow().is_empty());
}

#[test]
fn dispatch_a_pending_start_past_the_grace_frees_its_slot() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let mut opts = options(settings(&[("build", 1)], true), &["build"]);
    let explain = ready(&[("build", 1)]);
    pass(&store, &forge, &explain, &opts).unwrap();
    opts.now = NOW + 60 * 11;
    let later = pass(&store, &forge, &explain, &opts).unwrap();
    assert_eq!(later.started.len(), 1);
    assert_eq!(later.started[0].slot, 1);
}

#[test]
fn dispatch_timer_starts_only_when_a_switch_is_on_and_none_waits() {
    let explain = ready(&[]);
    // A switch on, no timer run: started.
    let forge_a = forge();
    let store = verified_store(&forge_a, &["build"]);
    let mut on = settings(&[("build", 1)], false);
    on.switches.health_actions = true;
    let report = pass(&store, &forge_a, &explain, &options(on.clone(), &["build"])).unwrap();
    assert_eq!(report.timer, TimerOutcome::Started);
    assert_eq!(dispatch_calls(&forge_a).len(), 1);
    // A timer run waiting: not started.
    for status in ["queued", "waiting", "in_progress"] {
        let forge_b = FakeForge::new();
        forge_b.default_workflow_dispatch(Ok(()));
        forge_b.push_runs_list(Ok(Vec::new()));
        forge_b.push_runs_list(Ok(vec![run("bongos timer", status)]));
        let store = FakeStore::new(&forge_b);
        let report = pass(&store, &forge_b, &explain, &options(on.clone(), &["build"])).unwrap();
        assert_eq!(report.timer, TimerOutcome::AlreadyWaiting, "{status}");
        assert!(dispatch_calls(&forge_b).is_empty(), "{status}");
    }
    // Both switches off: not started.
    let forge_c = forge();
    let store = FakeStore::new(&forge_c);
    let off = settings(&[("build", 1)], false);
    let report = pass(&store, &forge_c, &explain, &options(off, &["build"])).unwrap();
    assert_eq!(report.timer, TimerOutcome::NotNeeded);
    assert!(dispatch_calls(&forge_c).is_empty());
}

/// A pass at `NOW` arms a timer; a second pass `seconds` later sees the timer run listed as
/// `listed` (none when `None`). Returns the second pass's timer outcome and the record's stamp.
fn timer_second_pass(seconds: u64, listed: Option<&str>) -> (TimerOutcome, Option<u64>) {
    let explain = ready(&[]);
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let mut on = settings(&[("build", 1)], false);
    on.switches.health_actions = true;
    let mut opts = options(on, &["build"]);
    let first = pass(&store, &forge, &explain, &opts).unwrap();
    assert_eq!(first.timer, TimerOutcome::Started);
    assert_eq!(store.pass_record().unwrap().timer_started_at, Some(NOW));
    forge.push_runs_list(Ok(Vec::new()));
    forge.push_runs_list(Ok(listed
        .map(|status| vec![run("bongos timer", status)])
        .unwrap_or_default()));
    opts.now = NOW + seconds;
    let second = pass(&store, &forge, &explain, &opts).unwrap();
    (second.timer, store.pass_record().unwrap().timer_started_at)
}

#[test]
fn dispatch_a_pass_started_by_the_timer_arms_the_next_timer() {
    let after = 10 * 60 + 30;
    for listed in [None, Some("completed"), Some("in_progress")] {
        let (timer, stamp) = timer_second_pass(after, listed);
        assert_eq!(timer, TimerOutcome::Started, "{listed:?}");
        assert_eq!(stamp, Some(NOW + after), "{listed:?}");
    }
}

#[test]
fn dispatch_a_timer_really_waiting_is_not_duplicated() {
    for listed in ["queued", "waiting"] {
        let (timer, _) = timer_second_pass(10 * 60 + 30, Some(listed));
        assert_eq!(timer, TimerOutcome::AlreadyWaiting, "{listed}");
    }
    // A record a few minutes old, no timer listed yet: still waiting.
    let (timer, stamp) = timer_second_pass(3 * 60, None);
    assert_eq!(timer, TimerOutcome::AlreadyWaiting);
    assert_eq!(stamp, Some(NOW));
}

#[test]
fn dispatch_a_stale_stamp_survives_while_the_timer_waits_so_its_own_pass_arms_the_next() {
    let explain = ready(&[]);
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let mut on = settings(&[("build", 1)], false);
    on.switches.health_actions = true;
    let mut opts = options(on, &["build"]);
    let first = pass(&store, &forge, &explain, &opts).unwrap();
    assert_eq!(first.timer, TimerOutcome::Started);
    // The timer is still waiting after the stamp went stale.
    forge.push_runs_list(Ok(Vec::new()));
    forge.push_runs_list(Ok(vec![run("bongos timer", "waiting")]));
    opts.now = NOW + 10 * 60 + 30;
    let second = pass(&store, &forge, &explain, &opts).unwrap();
    assert_eq!(second.timer, TimerOutcome::AlreadyWaiting);
    assert_eq!(store.pass_record().unwrap().timer_started_at, Some(NOW));
    // That timer fires: its own in_progress run must not count as waiting.
    forge.push_runs_list(Ok(Vec::new()));
    forge.push_runs_list(Ok(vec![run("bongos timer", "in_progress")]));
    opts.now = NOW + 10 * 60 + 50;
    let third = pass(&store, &forge, &explain, &opts).unwrap();
    assert_eq!(third.timer, TimerOutcome::Started);
    assert_eq!(
        store.pass_record().unwrap().timer_started_at,
        Some(NOW + 10 * 60 + 50)
    );
}

#[test]
fn dispatch_empty_state_starts_nothing_and_writes_its_record() {
    // No hosted kind at all.
    let forge_a = forge();
    let store = FakeStore::new(&forge_a);
    let opts = options(settings(&[], false), &[]);
    let report = pass(&store, &forge_a, &ready(&[]), &opts).unwrap();
    assert!(report.started.is_empty());
    assert!(dispatch_calls(&forge_a).is_empty());
    assert_eq!(store.swaps.borrow().len(), 1);
    assert!(store.pass_record().unwrap().started.is_empty());
    // A hosted kind with nothing ready.
    let forge_b = forge();
    let store = verified_store(&forge_b, &["build"]);
    let opts = options(settings(&[("build", 2)], true), &["build"]);
    let report = pass(&store, &forge_b, &ready(&[("build", 0)]), &opts).unwrap();
    assert!(report.started.is_empty());
    assert!(report.text().contains("no job to start"));
    let lane_dispatches = dispatch_calls(&forge_b)
        .into_iter()
        .filter(|call| call[1] != TIMER_WORKFLOW)
        .count();
    assert_eq!(lane_dispatches, 0);
    assert_eq!(store.pass_record().unwrap().at, NOW);
}

#[test]
fn dispatch_a_failed_runs_list_ends_the_pass_before_any_start() {
    let forge = forge();
    forge.default_runs_list(Err(ForgeError::Other("boom".into())));
    let store = verified_store(&forge, &["build"]);
    let opts = options(settings(&[("build", 1)], true), &["build"]);
    let error = pass(&store, &forge, &ready(&[("build", 1)]), &opts).unwrap_err();
    assert!(matches!(error, PassError::RunsList { .. }), "{error:?}");
    assert!(error.to_string().contains("nothing was started"));
    // Only the timer is re-armed; no lane starts.
    let calls = dispatch_calls(&forge);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0][1], TIMER_WORKFLOW);
    assert!(store.swaps.borrow().is_empty());
}

/// A seam that records its pauses instead of sleeping.
#[derive(Default)]
struct Pausing {
    pauses: Vec<std::time::Duration>,
}

impl PassSeams for Pausing {
    fn pause(&mut self, duration: std::time::Duration) {
        self.pauses.push(duration);
    }
}

fn runs_list_calls(forge: &FakeForge) -> usize {
    forge
        .calls()
        .iter()
        .filter(|call| call.method == "runs_list")
        .count()
}

#[test]
fn dispatch_a_transient_runs_list_failure_is_asked_again_and_the_pass_goes_on() {
    let forge = forge();
    forge.push_runs_list(Err(ForgeError::Offline));
    let store = verified_store(&forge, &["build"]);
    let opts = options(settings(&[("build", 1)], true), &["build"]);
    let mut seams = Pausing::default();
    let report = run_pass(
        &store,
        forge.as_ref(),
        &mut seams,
        &ready(&[("build", 1)]),
        &opts,
    )
    .unwrap();
    assert_eq!(report.started.len(), 1);
    assert_eq!(seams.pauses.len(), 1);
    assert_eq!(seams.pauses[0], crate::retry::BACKOFF);
}

#[test]
fn dispatch_a_persistent_runs_list_failure_re_arms_the_timer_and_says_why() {
    let forge = forge();
    forge.default_runs_list(Err(ForgeError::Offline));
    let store = verified_store(&forge, &["build"]);
    let opts = options(settings(&[("build", 1)], true), &["build"]);
    let mut seams = Pausing::default();
    let error = run_pass(
        &store,
        forge.as_ref(),
        &mut seams,
        &ready(&[("build", 1)]),
        &opts,
    )
    .unwrap_err();
    assert!(matches!(error, PassError::RunsList { .. }), "{error:?}");
    let text = error.to_string();
    assert!(text.contains("timer: started"), "{text}");
    let calls = dispatch_calls(&forge);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0][1], TIMER_WORKFLOW);
    assert_eq!(runs_list_calls(&forge), 3);
    assert_eq!(seams.pauses.len(), 2);
}

#[test]
fn dispatch_a_failed_runs_list_leaves_the_timer_alone_when_it_is_not_wanted() {
    // Report only, or both switches off: no dispatch.
    for (report_only, on) in [(true, true), (false, false)] {
        let forge = forge();
        forge.default_runs_list(Err(ForgeError::Other("boom".into())));
        let store = verified_store(&forge, &["build"]);
        let mut opts = options(settings(&[("build", 1)], on), &["build"]);
        opts.report_only = report_only;
        let error = pass(&store, &forge, &ready(&[("build", 1)]), &opts).unwrap_err();
        assert!(matches!(error, PassError::RunsList { .. }), "{error:?}");
        assert!(dispatch_calls(&forge).is_empty(), "{report_only} {on}");
    }
}

#[test]
fn dispatch_a_failed_timer_re_arm_is_in_the_error_text() {
    let forge = forge();
    forge.default_runs_list(Err(ForgeError::Other("boom".into())));
    forge.push_workflow_dispatch(Err(ForgeError::Forbidden));
    let store = verified_store(&forge, &["build"]);
    let opts = options(settings(&[("build", 1)], true), &["build"]);
    let error = pass(&store, &forge, &ready(&[("build", 1)]), &opts).unwrap_err();
    let text = error.to_string();
    assert!(text.contains("timer: failed: forbidden"), "{text}");
}

#[test]
fn dispatch_a_failed_read_ends_the_pass_before_any_call() {
    let forge = forge();
    let mut store = verified_store(&forge, &["build"]);
    store.fail_read = true;
    let opts = options(settings(&[("build", 1)], true), &["build"]);
    let error = pass(&store, &forge, &ready(&[("build", 1)]), &opts).unwrap_err();
    assert!(matches!(error, PassError::State(_)));
    assert!(forge.calls().is_empty());
}

#[test]
fn dispatch_a_rate_limit_ends_the_pass_with_hosting_rate_limit_in_the_record() {
    let forge = forge();
    forge.push_runs_list(Err(ForgeError::RateLimited { resets_at: None }));
    let store = verified_store(&forge, &["build"]);
    let opts = options(settings(&[("build", 1)], true), &["build"]);
    let report = pass(&store, &forge, &ready(&[("build", 1)]), &opts).unwrap();
    assert!(dispatch_calls(&forge).is_empty());
    assert_eq!(report.failure.as_deref(), Some(HOSTING_RATE_LIMIT));
    let record = store.pass_record().unwrap();
    assert_eq!(record.failure.as_deref(), Some(HOSTING_RATE_LIMIT));
    assert!(record.started.is_empty());
}

#[test]
fn dispatch_a_rate_limit_on_a_dispatch_stops_the_calls_after_it() {
    let forge = forge();
    forge.push_workflow_dispatch(Err(ForgeError::RateLimited { resets_at: None }));
    let store = verified_store(&forge, &["build"]);
    let opts = options(settings(&[("build", 2)], true), &["build"]);
    let report = pass(&store, &forge, &ready(&[("build", 2)]), &opts).unwrap();
    assert_eq!(dispatch_calls(&forge).len(), 1);
    assert_eq!(report.failed.len(), 2);
    assert_eq!(report.failure.as_deref(), Some(HOSTING_RATE_LIMIT));
    assert!(matches!(report.timer, TimerOutcome::Failed(_)));
}

#[test]
fn dispatch_runs_only_as_the_dispatcher_engine() {
    let forge = forge();
    let store = FakeStore::new(&forge);
    let mut opts = options(settings(&[("build", 1)], true), &["build"]);
    opts.engine = "hosted-build-1".into();
    let error = pass(&store, &forge, &ready(&[("build", 1)]), &opts).unwrap_err();
    assert_eq!(error, PassError::NotDispatcher("hosted-build-1".into()));
    assert_eq!(*store.reads.borrow(), 0);
    assert!(forge.calls().is_empty());
}

#[test]
fn dispatch_a_lane_holding_its_task_is_not_idle() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    // Slot 1 runs and its lane holds a task; one more task is ready: a second job starts.
    store.put(lane_key("build", 1).unwrap(), "task = \"t1\"\n");
    forge.push_runs_list(Ok(vec![run("bongos build-1", "in_progress")]));
    let opts = options(settings(&[("build", 2)], true), &["build"]);
    let report = pass(&store, &forge, &ready(&[("build", 1)]), &opts).unwrap();
    let slots: Vec<u32> = report.started.iter().map(|s| s.slot).collect();
    assert_eq!(slots, [2]);
    // With the lane holding nothing, the live job is idle and takes the ready task itself.
    let forge = self::forge();
    let store = verified_store(&forge, &["build"]);
    forge.push_runs_list(Ok(vec![run("bongos build-1", "in_progress")]));
    let report = pass(&store, &forge, &ready(&[("build", 1)]), &opts).unwrap();
    assert!(report.started.is_empty());
}

#[test]
fn dispatch_reads_listed_hosted_records_and_starts_a_firing_with_its_input() {
    let forge = forge();
    let mut store = verified_store(&forge, &["build"]);
    store.listed = vec!["firing-f1".into(), PASS_RECORD.into()];
    store.put(
        RecordKey::Hosted("firing-f1".into()),
        "trigger = \"nightly\"\n",
    );
    let mut settings = settings(&[("build", 1)], true);
    settings.trigger_kind = Some("build".into());
    let opts = options(settings, &["build"]);
    let report = pass(&store, &forge, &ready(&[]), &opts).unwrap();
    assert_eq!(report.started.len(), 1);
    assert_eq!(report.started[0].firing.as_deref(), Some("f1"));
    assert!(dispatch_calls(&forge)[0].contains(&"firing=f1".to_string()));
    // The list is read after a fresh read fetched, then the whole key set is read once more.
    assert_eq!(*store.reads.borrow(), 2);
}

#[test]
fn dispatch_pause_input_marks_a_stated_reset_and_not_a_default_pause() {
    let seen = PauseSeen {
        version: "v1".into(),
        at: NOW,
    };
    let with_reason = |reason: &str| {
        let mut records = Records::new();
        records.insert(
            RecordKey::Hosted(PAUSE_RECORD.into()),
            Stored {
                version: "v1".into(),
                body: toml::to_string(&PauseRecord {
                    until: NOW + 3600,
                    reason: Some(reason.to_string()),
                    since: Some(NOW),
                })
                .unwrap(),
            },
        );
        pause_input(&records, Some(&seen), NOW)
            .unwrap()
            .stated_reset
    };
    assert!(with_reason("usage limit reached by run 7 of task t1"));
    assert!(!with_reason(&format!(
        "usage limit reached by run 7 of task t1; {DEFAULT_PAUSE_MARKER} of 30 minutes"
    )));
}

#[test]
fn dispatch_pause_input_flags_a_logged_out_pause() {
    let seen = PauseSeen {
        version: "v1".into(),
        at: NOW,
    };
    let flag = |reason: &str| {
        let mut records = Records::new();
        records.insert(
            RecordKey::Hosted(PAUSE_RECORD.into()),
            Stored {
                version: "v1".into(),
                body: toml::to_string(&PauseRecord {
                    until: NOW + 3600,
                    reason: Some(reason.to_string()),
                    since: Some(NOW),
                })
                .unwrap(),
            },
        );
        pause_input(&records, Some(&seen), NOW)
            .unwrap()
            .agent_logged_out
    };
    assert!(flag(&format!(
        "{AGENT_LOGGED_OUT_REASON} by run 7 of task t1"
    )));
    assert!(!flag("usage limit reached by run 7 of task t1"));
}

#[test]
fn dispatch_a_pause_holds_until_it_ends() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    store.put(
        RecordKey::Hosted(PAUSE_RECORD.into()),
        &format!("until = {}\n", NOW + 30 * 60),
    );
    let opts = options(settings(&[("build", 1)], true), &["build"]);
    let report = pass(&store, &forge, &ready(&[("build", 1)]), &opts).unwrap();
    assert_eq!(report.plan.held, Some(Hold::Paused { until_minutes: 30 }));
    assert!(report.started.is_empty());
    assert_eq!(store.pass_record().unwrap().pause_seen.unwrap().at, NOW);
}

/// A store whose reads answer what was there before another pass wrote: the second of two
/// dispatchers that read at once. Its writes go to the shared store, which checks versions.
struct ReadBefore<'a> {
    shared: &'a FakeStore,
    snapshot: Records,
}

impl PassStore for ReadBefore<'_> {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        Ok(keys
            .iter()
            .filter_map(|key| Some((key.clone(), self.snapshot.get(key)?.clone())))
            .collect())
    }

    fn list_hosted(&self) -> Result<Vec<String>, String> {
        self.shared.list_hosted()
    }

    fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String> {
        self.shared.swap(writes)
    }
}

#[test]
fn dispatch_of_two_passes_that_read_at_once_only_one_starts_jobs() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    store.put(RecordKey::Hosted(PASS_RECORD.into()), "at = 1\n");
    let opts = options(settings(&[("build", 2)], true), &["build"]);
    let explain = ready(&[("build", 2)]);
    // Both passes read the same pass record; the first one's swap lands.
    let snapshot = store.records.borrow().clone();
    let first = pass(&store, &forge, &explain, &opts).unwrap();
    assert_eq!(first.started.len(), 2);
    let after_first = lane_dispatches(&forge);
    let second = run_pass(
        &ReadBefore {
            shared: &store,
            snapshot,
        },
        &*forge,
        &mut EmptySeams,
        &explain,
        &opts,
    );
    // The second's swap names the version both read, which is gone: it starts nothing.
    assert!(matches!(second, Err(PassError::State(_))), "{second:?}");
    assert_eq!(lane_dispatches(&forge), after_first);
    assert_eq!(store.swaps.borrow().len(), 1);
}

/// The keys `explain` was handed records for, and an explain that notes them.
fn queue_keys_seen(
    store: &FakeStore,
    forge: &FakeForge,
    queues: &[&str],
) -> (Vec<RecordKey>, Vec<RecordKey>) {
    let mut opts = options(settings(&[("build", 1)], true), &["build"]);
    opts.queues = queues.iter().map(|name| name.to_string()).collect();
    let seen: RefCell<Vec<RecordKey>> = RefCell::new(Vec::new());
    let explain = |records: &Records| {
        *seen.borrow_mut() = records.keys().cloned().collect();
        BTreeMap::new()
    };
    pass(store, forge, &explain, &opts).unwrap();
    let all = seen.into_inner();
    let queue_keys = all
        .iter()
        .filter(|key| matches!(key, RecordKey::Queue(_)))
        .cloned()
        .collect();
    (all, queue_keys)
}

#[test]
fn empty_queues_leave_the_read_without_queue_keys() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    store.put(RecordKey::Queue("q1".into()), "seq = 1\n");
    let (_, queue_keys) = queue_keys_seen(&store, &forge, &[]);
    assert!(queue_keys.is_empty(), "{queue_keys:?}");
}

#[test]
fn named_queues_reach_explain_with_their_records() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    store.put(RecordKey::Queue("q1".into()), "seq = 1\n");
    store.put(RecordKey::Queue("q2".into()), "seq = 2\n");
    store.put(RecordKey::Queue("other".into()), "seq = 3\n");
    let (_, mut queue_keys) = queue_keys_seen(&store, &forge, &["q1", "q2"]);
    queue_keys.sort_by_key(|key| format!("{key:?}"));
    assert_eq!(
        queue_keys,
        [RecordKey::Queue("q1".into()), RecordKey::Queue("q2".into())]
    );
}

#[test]
fn a_missing_queue_record_is_absent_from_what_explain_sees() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    store.put(RecordKey::Queue("q1".into()), "seq = 1\n");
    let (_, queue_keys) = queue_keys_seen(&store, &forge, &["q1", "gone"]);
    assert_eq!(queue_keys, [RecordKey::Queue("q1".into())]);
}

fn budget_options(settings: HostedSettings, kinds: &[&str]) -> PassOptions {
    PassOptions {
        budget: true,
        ..options(settings, kinds)
    }
}

/// An explain that assigns each kind ready work items with the ids given.
fn items(per_kind: &[(&str, &[&str])]) -> impl Fn(&Records) -> BTreeMap<String, Vec<WorkItem>> {
    let map: BTreeMap<String, Vec<WorkItem>> = per_kind
        .iter()
        .map(|(kind, ids)| {
            let work = ids
                .iter()
                .map(|id| WorkItem {
                    id: id.to_string(),
                    ..WorkItem::default()
                })
                .collect();
            (kind.to_string(), work)
        })
        .collect();
    move |_| map.clone()
}

fn seen(id: &str, at: u64) -> UnitSeen {
    UnitSeen { id: id.into(), at }
}

fn picks(entries: &[StartEntry]) -> Vec<Option<String>> {
    entries.iter().map(|entry| entry.pick.clone()).collect()
}

#[test]
fn budget_waiting_seen_keeps_a_first_sighting_across_passes() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let mut opts = budget_options(settings(&[("build", 1)], true), &["build"]);
    pass(&store, &forge, &items(&[("build", &["a", "b"])]), &opts).unwrap();
    let first = store.pass_record().unwrap();
    assert_eq!(first.waiting_seen, vec![seen("a", NOW), seen("b", NOW)]);
    assert_eq!(
        first.waiting,
        vec![Waiting {
            id: "b".into(),
            class: "step".into(),
            kind: Some("build".into()),
            since: Some(NOW),
            reason: "cap of build is full".into(),
        }]
    );

    // Two minutes later `a` is taken, `b` still waits and `c` is new.
    opts.now = NOW + 120;
    pass(&store, &forge, &items(&[("build", &["b", "c"])]), &opts).unwrap();
    let second = store.pass_record().unwrap();
    assert_eq!(
        second.waiting_seen,
        vec![seen("b", NOW), seen("c", NOW + 120)]
    );
    assert_eq!(
        second
            .waiting
            .iter()
            .map(|wait| (wait.id.as_str(), wait.since))
            .collect::<Vec<_>>(),
        [("c", Some(NOW + 120))]
    );
}

#[test]
fn budget_each_pick_is_recorded_before_dispatch_and_kept_in_pending() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let mut opts = budget_options(settings(&[("build", 2)], true), &["build"]);
    pass(&store, &forge, &items(&[("build", &["a", "b"])]), &opts).unwrap();
    {
        let swaps = store.swaps.borrow();
        let (writes, dispatches_before) = &swaps[0];
        assert_eq!(*dispatches_before, 0, "the picks precede every dispatch");
        let written = PassRecord::parse(&writes[0].body).unwrap();
        assert_eq!(
            picks(&written.started),
            [Some("a".to_string()), Some("b".to_string())]
        );
        assert_eq!(picks(&written.pending), picks(&written.started));
    }
    assert_eq!(lane_dispatches(&forge), 2);

    // The next pass, before any run shows the starts: the picks stay with their starts.
    opts.now = NOW + 60;
    pass(&store, &forge, &items(&[("build", &[])]), &opts).unwrap();
    let record = store.pass_record().unwrap();
    assert!(record.started.is_empty());
    assert_eq!(
        record
            .pending
            .iter()
            .map(|entry| (entry.slot, entry.pick.clone()))
            .collect::<Vec<_>>(),
        [(1, Some("a".to_string())), (2, Some("b".to_string()))]
    );
}

#[test]
fn budget_a_failed_dispatch_clears_its_pick() {
    let forge = forge();
    forge.push_workflow_dispatch(Err(ForgeError::Offline));
    let store = verified_store(&forge, &["build"]);
    let opts = budget_options(settings(&[("build", 2)], true), &["build"]);
    let report = pass(&store, &forge, &items(&[("build", &["a", "b"])]), &opts).unwrap();
    assert_eq!(report.failed.len(), 1);
    let record = store.pass_record().unwrap();
    assert_eq!(
        record
            .pending
            .iter()
            .map(|entry| (entry.slot, entry.pick.clone()))
            .collect::<Vec<_>>(),
        [(1, None), (2, Some("b".to_string()))]
    );
}

#[test]
fn budget_live_matches_the_listing() {
    let forge = FakeForge::new();
    forge.push_runs_list(Ok(vec![
        run("bongos build-1", "in_progress"),
        run("bongos build-2", "queued"),
        run("bongos build-3", "completed"),
        run("bongos other-1", "in_progress"),
    ]));
    forge.default_runs_list(Ok(Vec::new()));
    forge.default_workflow_dispatch(Ok(()));
    forge.default_file_view(Ok(FileContent {
        text: served(),
        sha: "s".into(),
    }));
    let store = verified_store(&forge, &["build"]);
    let opts = budget_options(settings(&[("build", 4)], true), &["build"]);
    pass(&store, &forge, &items(&[("build", &[])]), &opts).unwrap();
    let record = store.pass_record().unwrap();
    assert_eq!(record.live, Some(2));
    assert_eq!(record.fan_live, Some(0));
}

#[test]
fn budget_lowered_from_40_to_10_with_30_live_starts_and_cancels_nothing() {
    let forge = FakeForge::new();
    let live: Vec<RunInfo> = (1..=30)
        .map(|slot| run(&format!("bongos build-{slot}"), "in_progress"))
        .collect();
    forge.push_runs_list(Ok(live.clone()));
    forge.push_runs_list(Ok(Vec::new()));
    forge.push_runs_list(Ok(live));
    forge.default_runs_list(Ok(Vec::new()));
    forge.default_workflow_dispatch(Ok(()));
    forge.default_file_view(Ok(FileContent {
        text: served(),
        sha: "s".into(),
    }));
    let store = verified_store(&forge, &["build"]);
    // The job of slot 25, above the new cap of 6, holds a task.
    let above = lane_key("build", 25).unwrap();
    store.put(above.clone(), "task = \"t9\"\n");
    let mut lowered = HostedSettings::parse("schema = 1\n[caps]\nhosted_jobs = 10\n").unwrap();
    lowered.switches.dispatch = true;
    let opts = budget_options(lowered.clone(), &["build"]);
    let work = items(&[("build", &["a", "b", "c", "d", "e"])]);
    let report = pass(&store, &forge, &work, &opts).unwrap();

    assert!(report.plan.starts.is_empty(), "{:?}", report.plan.starts);
    assert!(report.started.is_empty());
    assert_eq!(lane_dispatches(&forge), 0);
    assert!(report.plan.ghosts.is_empty());
    assert!(report.seams.canceled.is_empty());
    assert!(
        report.records.contains_key(&above),
        "the lane ref above the cap is read"
    );
    let record = store.pass_record().unwrap();
    assert!(record.canceled.is_empty());
    assert_eq!(record.live, Some(30));

    // Without the budget only the slots of the cap are read.
    let opts = options(lowered, &["build"]);
    let report = pass(&store, &forge, &work, &opts).unwrap();
    assert!(!report.records.contains_key(&above));
}

#[test]
fn budget_off_writes_the_record_as_before() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let opts = options(settings(&[("build", 1)], true), &["build"]);
    pass(&store, &forge, &items(&[("build", &["a", "b"])]), &opts).unwrap();
    let swaps = store.swaps.borrow();
    let body = &swaps[0].0[0].body;
    let table: toml::Table = body.parse().unwrap();
    let mut keys: Vec<&str> = table.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "at",
            "canceled",
            "gave_back",
            "pending",
            "skipped",
            "started",
            "timer_started_at"
        ],
        "{body}"
    );
    for list in ["started", "pending"] {
        for entry in table[list].as_array().unwrap() {
            let mut fields: Vec<&str> = entry
                .as_table()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            fields.sort_unstable();
            assert_eq!(fields, ["at", "kind", "slot"], "{body}");
        }
    }
}

fn start_of(kind: &str, slot: u32, at: u64, pick: Option<&str>) -> StartEntry {
    StartEntry {
        kind: kind.to_string(),
        slot,
        at,
        firing: None,
        pick: pick.map(str::to_string),
    }
}

/// A store whose pass record holds `pending`.
fn store_pending(pending: Vec<StartEntry>) -> FakeStore {
    let store = FakeStore::new(&FakeForge::new());
    let record = PassRecord {
        at: NOW,
        pending,
        ..PassRecord::default()
    };
    store.put(
        RecordKey::Hosted(PASS_RECORD.into()),
        &record.to_toml_string(),
    );
    store
}

#[test]
fn a_hosted_engine_id_names_the_kind_and_slot_of_a_planned_pick() {
    assert_eq!(
        engine_kind_slot("hosted-build-2"),
        Some(("build".to_string(), 2))
    );
    assert_eq!(
        engine_kind_slot("hosted-code-review-10"),
        Some(("code-review".to_string(), 10))
    );
    assert_eq!(engine_kind_slot("hosted-build"), None);
    assert_eq!(engine_kind_slot("hosted-build-x"), None);
    assert_eq!(engine_kind_slot("hosted--1"), None);
    assert_eq!(engine_kind_slot(DISPATCHER_ENGINE), None);
    assert_eq!(
        engine_kind_slot(&slot_engine("fix", 3)),
        Some(("fix".to_string(), 3))
    );
}

#[test]
fn the_planned_pick_of_a_slot_is_that_of_its_pending_start() {
    let record = PassRecord {
        pending: vec![
            start_of("build", 1, NOW, Some("bugs-1")),
            start_of("build", 2, NOW, Some("task-7")),
            start_of("review", 1, NOW, Some("other")),
            start_of("build", 3, NOW, None),
        ],
        // A start of an earlier pass this one only reports does not count.
        started: vec![start_of("build", 4, NOW, Some("started-only"))],
        ..PassRecord::default()
    };
    assert_eq!(pick_for(&record, "build", 1).as_deref(), Some("bugs-1"));
    assert_eq!(pick_for(&record, "build", 2).as_deref(), Some("task-7"));
    assert_eq!(pick_for(&record, "review", 1).as_deref(), Some("other"));
    assert_eq!(pick_for(&record, "build", 3), None);
    assert_eq!(pick_for(&record, "build", 4), None);
    assert_eq!(pick_for(&record, "build", 5), None);
}

#[test]
fn the_latest_pending_start_of_a_slot_gives_its_planned_pick() {
    let record = PassRecord {
        pending: vec![
            start_of("build", 1, NOW - 600, Some("old")),
            start_of("build", 1, NOW, Some("new")),
            start_of("build", 1, NOW - 60, Some("middle")),
        ],
        ..PassRecord::default()
    };
    assert_eq!(pick_for(&record, "build", 1).as_deref(), Some("new"));
}

#[test]
fn the_planned_pick_is_read_from_the_pass_record_of_the_engines_slot() {
    let store = store_pending(vec![
        start_of("build", 1, NOW, Some("bugs-12")),
        start_of("build", 2, NOW, Some("task-7")),
    ]);
    assert_eq!(
        planned_pick_of(&store, "hosted-build-2").as_deref(),
        Some("task-7")
    );
    assert_eq!(*store.reads.borrow(), 1);
    // No hosted slot: nothing is read.
    assert_eq!(planned_pick_of(&store, DISPATCHER_ENGINE), None);
    assert_eq!(*store.reads.borrow(), 1);
}

#[test]
fn an_unreadable_pass_record_gives_no_planned_pick() {
    // The remote cannot be read.
    let mut store = store_pending(vec![start_of("build", 1, NOW, Some("bugs-12"))]);
    store.fail_read = true;
    assert_eq!(planned_pick_of(&store, "hosted-build-1"), None);
    // A record that is not a pass record.
    let garbage = store_pending(Vec::new());
    garbage.put(
        RecordKey::Hosted(PASS_RECORD.into()),
        "pending = [[[ not toml",
    );
    assert_eq!(planned_pick_of(&garbage, "hosted-build-1"), None);
    // No record.
    let empty = FakeStore::new(&FakeForge::new());
    assert_eq!(planned_pick_of(&empty, "hosted-build-1"), None);
}

/// Seams whose health and watchers steps answer the given reports.
struct Answering {
    health: SeamReport,
    watchers: SeamReport,
}

impl PassSeams for Answering {
    fn health(&mut self, _input: &SeamInput) -> SeamReport {
        self.health.clone()
    }

    fn watchers(&mut self, _input: &SeamInput) -> SeamReport {
        self.watchers.clone()
    }
}

#[test]
fn the_pass_merges_the_watch_alerts_and_records_the_fired_keys() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let opts = options(settings(&[("build", 1)], false), &["build"]);
    let alert = WatchAlert {
        watcher: "overrun".into(),
        run: "6501".into(),
        task: Some("t1".into()),
        key: "overrun:6501:build".into(),
        text: "run 6501 node build overran by silence".into(),
        hard: true,
    };
    let mut seams = Answering {
        health: SeamReport {
            notes: vec!["health: halted task t1: trigger page pushed alerts#1".into()],
            ..SeamReport::default()
        },
        watchers: SeamReport {
            watch_alerts: vec![alert.clone()],
            stops_fired: vec![alert.key.clone()],
            ..SeamReport::default()
        },
    };
    let report = run_pass(&store, &*forge, &mut seams, &ready(&[]), &opts).unwrap();
    assert_eq!(report.seams.watch_alerts, vec![alert.clone()]);
    assert!(report.seams.watch_complete());
    let record = store.pass_record().unwrap();
    assert_eq!(record.stops_fired, vec![alert.key.clone()]);

    // A watchers step that judged nothing makes the pass's watch incomplete; the keys it carried
    // are written as they were.
    seams.watchers = SeamReport {
        stops_fired: vec![alert.key.clone()],
        watch_incomplete: true,
        ..SeamReport::default()
    };
    let report = run_pass(&store, &*forge, &mut seams, &ready(&[]), &opts).unwrap();
    assert!(!report.seams.watch_complete());
    assert_eq!(store.pass_record().unwrap().stops_fired, vec![alert.key]);
}

#[test]
fn a_pass_with_the_empty_seams_is_watch_complete_and_records_no_fired_keys() {
    assert!(SeamReport::default().watch_complete());
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let opts = options(settings(&[("build", 1)], false), &["build"]);
    let report = pass(&store, &forge, &ready(&[]), &opts).unwrap();
    assert!(report.seams.watch_complete());
    assert!(report.seams.watch_alerts.is_empty());
    assert!(store.pass_record().unwrap().stops_fired.is_empty());
}

#[test]
fn a_pass_record_without_fired_keys_parses_and_serializes_as_before() {
    // A record written before the fired keys were kept.
    let old = "at = 5\nstarted = []\npending = []\ngave_back = []\ncanceled = []\nskipped = [\"dispatch is off\"]\n";
    let record = PassRecord::parse(old).expect("an older record parses");
    assert!(record.stops_fired.is_empty());
    assert_eq!(record.to_toml_string(), old, "byte-identical");

    let with = PassRecord {
        stops_fired: vec!["overrun:6501:build".into()],
        ..record
    };
    let text = with.to_toml_string();
    assert!(
        text.contains("stops_fired = [\"overrun:6501:build\"]"),
        "{text}"
    );
    assert_eq!(PassRecord::parse(&text), Some(with));
}

#[test]
fn a_pass_record_without_lock_sightings_parses_empty_and_one_with_them_round_trips() {
    let old = "at = 5\nstarted = []\npending = []\ngave_back = []\ncanceled = []\nskipped = []\n";
    let record = PassRecord::parse(old).expect("an older record parses");
    assert!(record.locks_seen.is_empty());
    assert!(!record.to_toml_string().contains("locks_seen"));

    let with = PassRecord {
        locks_seen: vec![LockSeen {
            name: "dead-slot".into(),
            holder: "hosted-build-1".into(),
            taken_at: 7,
            at: 5,
        }],
        ..record
    };
    let text = with.to_toml_string();
    assert!(text.contains("locks_seen"), "{text}");
    assert_eq!(PassRecord::parse(&text), Some(with));
}

/// Seams whose fix pass names `stale` changed-file records, counting how often it was asked.
struct StaleChanged {
    stale: Vec<(String, String)>,
    waits: Vec<String>,
    asked: u32,
}

impl PassSeams for StaleChanged {
    fn fix_pass(&mut self) -> FixPass {
        self.asked += 1;
        FixPass {
            stale_changed: self.stale.clone(),
            waits: self.waits.clone(),
        }
    }
}

fn changed_version(store: &FakeStore, task: &str) -> Option<String> {
    store
        .records
        .borrow()
        .get(&bongos_hosted_model::changed::changed_key(task))
        .map(|stored| stored.version.clone())
}

// A finished task's record is deleted at the version the plan read, each alone: one that a newer
// write replaced keeps the newer record. A report-only pass deletes nothing.
#[test]
fn a_stale_changed_record_is_deleted_at_its_version_and_never_by_a_report_only_pass() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    store.put(bongos_hosted_model::changed::changed_key("done"), "{}");
    store.put(bongos_hosted_model::changed::changed_key("rewritten"), "{}");
    let done = changed_version(&store, "done").unwrap();
    let mut seams = StaleChanged {
        stale: vec![
            ("rewritten".to_string(), "an older version".to_string()),
            ("done".to_string(), done.clone()),
        ],
        asked: 0,
        waits: Vec::new(),
    };
    let mut opts = options(settings(&[("build", 1)], true), &["build"]);
    opts.report_only = true;
    run_pass(&store, &*forge, &mut seams, &ready(&[]), &opts).unwrap();
    assert_eq!(seams.asked, 0);
    assert_eq!(changed_version(&store, "done"), Some(done));

    opts.report_only = false;
    let report = run_pass(&store, &*forge, &mut seams, &ready(&[]), &opts).unwrap();
    assert_eq!(changed_version(&store, "done"), None);
    assert!(changed_version(&store, "rewritten").is_some());
    assert!(
        report
            .seams
            .notes
            .iter()
            .any(|note| note.starts_with("the changed-file record of rewritten was not deleted")),
        "{:?}",
        report.seams.notes
    );
}

// A delete that fails is noted, the record stays, and the next pass deletes it.
#[test]
fn a_failed_changed_record_delete_is_noted_and_retried_next_pass() {
    let forge = forge();
    let mut store = verified_store(&forge, &["build"]);
    store.put(bongos_hosted_model::changed::changed_key("done"), "{}");
    let version = changed_version(&store, "done").unwrap();
    let mut seams = StaleChanged {
        stale: vec![("done".to_string(), version)],
        asked: 0,
        waits: Vec::new(),
    };
    let opts = options(settings(&[("build", 1)], true), &["build"]);
    store.fail_delete = true;
    let report = run_pass(&store, &*forge, &mut seams, &ready(&[]), &opts).unwrap();
    assert!(changed_version(&store, "done").is_some());
    let note = "the changed-file record of done was not deleted: the remote cannot be reached";
    assert!(
        report.seams.notes.iter().any(|seen| seen == note),
        "{:?}",
        report.seams.notes
    );
    assert!(
        store
            .pass_record()
            .unwrap()
            .skipped
            .iter()
            .any(|seen| seen == note)
    );

    store.fail_delete = false;
    let report = run_pass(&store, &*forge, &mut seams, &ready(&[]), &opts).unwrap();
    assert_eq!(changed_version(&store, "done"), None);
    assert!(!report.seams.notes.iter().any(|seen| seen == note));
}

#[test]
fn a_pass_record_without_fix_waits_reads_and_one_with_them_round_trips() {
    let old = "at = 5\nstarted = []\npending = []\ngave_back = []\ncanceled = []\nskipped = []\n";
    let record = PassRecord::parse(old).expect("an older record parses");
    assert!(record.fix_waits.is_empty());
    assert_eq!(record.to_toml_string(), old, "no field without waits");

    let wait = "fixes#3 waits: waits for task group Invoice export (area billing)";
    let with = PassRecord {
        fix_waits: vec![wait.into()],
        ..record
    };
    assert_eq!(PassRecord::parse(&with.to_toml_string()), Some(with));
}

#[test]
fn a_pass_writes_the_waits_of_its_fix_pass_into_its_record() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let wait = "fixes#3 waits: waits for task group Invoice export (area billing)";
    let mut seams = StaleChanged {
        stale: Vec::new(),
        asked: 0,
        waits: vec![wait.to_string()],
    };
    let opts = options(settings(&[("build", 1)], true), &["build"]);
    let report = run_pass(&store, &*forge, &mut seams, &ready(&[]), &opts).unwrap();
    assert_eq!(report.record.unwrap().fix_waits, vec![wait.to_string()]);
    assert_eq!(
        store.pass_record().unwrap().fix_waits,
        vec![wait.to_string()]
    );

    seams.waits.clear();
    run_pass(&store, &*forge, &mut seams, &ready(&[]), &opts).unwrap();
    assert!(store.pass_record().unwrap().fix_waits.is_empty());
}

#[test]
fn an_old_pause_record_with_only_until_parses_with_no_reason() {
    let record: PauseRecord = toml::from_str("until = 1800000000\n").unwrap();
    assert_eq!(record.until, 1_800_000_000);
    assert_eq!(record.reason, None);
    assert_eq!(record.since, None);
    assert_eq!(toml::to_string(&record).unwrap(), "until = 1800000000\n");
}

fn failed_run(id: u64, name: &str, created_at: &str) -> RunInfo {
    RunInfo {
        id,
        conclusion: Some("failure".into()),
        created_at: created_at.into(),
        ..run(name, "completed")
    }
}

#[test]
fn dispatch_a_kind_whose_runs_fail_before_a_claim_is_held_and_starts_nothing() {
    use bongos_hosted_model::dispatch::KindHoldReason;
    let forge = FakeForge::new();
    forge.default_runs_list(Ok(vec![
        failed_run(11, "bongos build-1", "2027-01-15T08:00:00Z"),
        failed_run(12, "bongos build-1", "2027-01-15T08:10:00Z"),
        failed_run(13, "bongos build-1", "2027-01-15T08:20:00Z"),
    ]));
    forge.default_workflow_dispatch(Ok(()));
    forge.default_file_view(Ok(FileContent {
        text: served(),
        sha: "s".into(),
    }));
    let store = verified_store(&forge, &["build", "docs"]);
    let opts = options(
        settings(&[("build", 2), ("docs", 1)], true),
        &["build", "docs"],
    );
    let report = pass(&store, &forge, &ready(&[("build", 2), ("docs", 1)]), &opts).unwrap();
    let record = store.pass_record().unwrap();
    assert_eq!(record.kind_holds.len(), 1, "{record:?}");
    assert_eq!(record.kind_holds[0].kind, "build");
    assert_eq!(
        record.kind_holds[0].reason,
        KindHoldReason::FailedBeforeClaim
    );
    assert!(
        record
            .skipped
            .iter()
            .any(|line| line.contains("kind build is held")),
        "{record:?}"
    );
    let calls = dispatch_calls(&forge);
    assert!(
        !calls
            .iter()
            .any(|call| call.iter().any(|arg| arg == "bongos-lane-build.yml")),
        "{calls:?}"
    );
    assert!(
        calls
            .iter()
            .any(|call| call.iter().any(|arg| arg == "bongos-lane-docs.yml")),
        "{calls:?}"
    );
    assert!(
        report.text().contains("kind build is held"),
        "{}",
        report.text()
    );
}

#[test]
fn dispatch_a_start_refused_for_authentication_is_its_own_stated_reason() {
    use bongos_hosted_model::dispatch::KindHoldReason;
    let forge = forge();
    forge.push_workflow_dispatch(Err(ForgeError::Forbidden));
    let store = verified_store(&forge, &["build"]);
    let opts = options(settings(&[("build", 1)], true), &["build"]);
    let report = pass(&store, &forge, &ready(&[("build", 1)]), &opts).unwrap();
    let record = store.pass_record().unwrap();
    assert_eq!(record.kind_holds.len(), 1, "{record:?}");
    assert_eq!(record.kind_holds[0].kind, "build");
    assert_eq!(record.kind_holds[0].reason, KindHoldReason::AuthRefused);
    assert_eq!(report.kind_holds(), record.kind_holds.as_slice());
    assert!(
        report.text().contains("authentication"),
        "{}",
        report.text()
    );
}

#[test]
fn dispatch_failed_runs_whose_claims_were_given_back_between_passes_do_not_hold_the_kind() {
    let forge = FakeForge::new();
    forge.default_runs_list(Ok(vec![
        failed_run(11, "bongos build-1", "2027-01-15T08:00:00Z"),
        failed_run(12, "bongos build-1", "2027-01-15T08:10:00Z"),
        failed_run(13, "bongos build-1", "2027-01-15T08:20:00Z"),
    ]));
    forge.default_workflow_dispatch(Ok(()));
    forge.default_file_view(Ok(FileContent {
        text: served(),
        sha: "s".into(),
    }));
    let mut store = verified_store(&forge, &["build"]);
    // Each run claimed a task and gave it back before any pass saw the claim: only the marker
    // its claim wrote is left.
    for id in [11, 12, 13] {
        let name = format!("claimed-{id}");
        store.put(RecordKey::Hosted(name.clone()), "task = \"t1\"\n");
        store.listed.push(name);
    }
    let opts = options(settings(&[("build", 2)], true), &["build"]);
    pass(&store, &forge, &ready(&[("build", 2)]), &opts).unwrap();
    let record = store.pass_record().unwrap();
    assert!(record.kind_holds.is_empty(), "{record:?}");
    assert_eq!(record.claimed_runs, vec!["11", "12", "13"]);
    assert!(
        dispatch_calls(&forge)
            .iter()
            .any(|call| call.iter().any(|arg| arg == "bongos-lane-build.yml")),
    );
    // The pass record names the runs now, so their markers are gone.
    assert!(
        !store
            .records
            .borrow()
            .keys()
            .any(|key| matches!(key, RecordKey::Hosted(name) if name.starts_with("claimed-"))),
    );
}

fn keys(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(kind, key)| (kind.to_string(), key.to_string()))
        .collect()
}

fn failed_hold(kind: &str, probe: bool) -> bongos_hosted_model::dispatch::KindHold {
    bongos_hosted_model::dispatch::KindHold {
        kind: kind.into(),
        failed: 3,
        reason: bongos_hosted_model::dispatch::KindHoldReason::FailedBeforeClaim,
        newest_failed_age_minutes: 10,
        probe,
    }
}

#[test]
fn dispatch_a_held_kind_whose_lane_file_key_changed_is_probed_and_an_unchanged_one_is_not() {
    let previous = keys(&[("build", "aaa"), ("review", "bbb")]);
    let current = keys(&[("build", "aaa"), ("review", "ccc")]);
    assert_eq!(changed_hold_keys(&previous, &current), vec!["review"]);
    assert!(changed_hold_keys(&previous, &previous).is_empty());
    // A kind with no key now (no verify record) is not changed.
    assert!(changed_hold_keys(&previous, &BTreeMap::new()).is_empty());
}

#[test]
fn dispatch_hold_keys_are_recorded_when_held_and_when_probed_and_dropped_when_released() {
    use bongos_hosted_model::dispatch::Start;
    let current = keys(&[("build", "new"), ("review", "new")]);
    let holds = [failed_hold("build", true), failed_hold("review", false)];
    let previous = keys(&[("build", "old"), ("review", "old"), ("gone", "old")]);
    // A probe that starts takes the current key; a hold that waits and a kind no longer held
    // do not.
    let starts = [Start {
        kind: "build".into(),
        slot: 1,
    }];
    assert_eq!(
        next_hold_keys(&previous, &current, &holds, &starts),
        keys(&[("build", "new"), ("review", "old")])
    );
    // A probe that does not start keeps its key; a newly held kind takes the current one.
    assert_eq!(
        next_hold_keys(&previous, &current, &holds, &[]),
        keys(&[("build", "old"), ("review", "old")])
    );
    assert_eq!(
        next_hold_keys(&BTreeMap::new(), &current, &holds, &[]),
        current
    );
}
