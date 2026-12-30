use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_forge::{CacheEntry, FakeForge, ForgeError, RunInfo};
use bongos_hosted_model::cache_key;
use bongos_hosted_model::generate::{content_hash, header_hash};
use bongos_hosted_model::plan::{KeyedCache, PlanCache, PlanWarm};
use bongos_hosted_model::warm::run_name;
use bongos_project_profile_model::format::CacheBudget;
use bongos_project_repo_model::authority::RecordKey;

use crate::dispatch::*;
use crate::dispatch_tests as dt;
use crate::dispatch_tests::{FakeStore, forge, ready, settings};
use crate::warm_pass::{WARM_WORKFLOW, WarmSeam};

const NOW: u64 = 1_800_000_000;
const HOUR: u64 = 3600;
const LOCK: &str = "locks/app.lock";

/// A warm seam over fixed answers, which notes each call it gets.
struct FakeWarm {
    profiles: Vec<PlanWarm>,
    caches: Vec<PlanCache>,
    tip: Result<String, String>,
    files: BTreeMap<String, String>,
    blobs_error: Option<String>,
    calls: Vec<String>,
}

impl WarmSeam for FakeWarm {
    fn profiles(&self) -> &[PlanWarm] {
        &self.profiles
    }

    fn caches(&self) -> &[PlanCache] {
        &self.caches
    }

    fn tip(&mut self, repository: &str) -> Result<String, String> {
        self.calls.push(format!("tip {repository}"));
        self.tip.clone()
    }

    fn blob_shas(
        &mut self,
        repository: &str,
        commit: &str,
        paths: &[String],
    ) -> Result<BTreeMap<String, String>, String> {
        self.calls.push(format!("blob_shas {repository} {commit}"));
        if let Some(error) = &self.blobs_error {
            return Err(error.clone());
        }
        Ok(self
            .files
            .iter()
            .filter(|(file, _)| {
                paths
                    .iter()
                    .any(|path| *file == path || file.starts_with(&format!("{path}/")))
            })
            .map(|(file, sha)| (file.clone(), sha.clone()))
            .collect())
    }
}

struct WarmSeams(FakeWarm);

impl PassSeams for WarmSeams {
    fn warm(&mut self) -> Option<&mut dyn WarmSeam> {
        Some(&mut self.0)
    }
}

fn seams(tip: &str, lock_sha: &str) -> WarmSeams {
    WarmSeams(FakeWarm {
        profiles: vec![PlanWarm {
            profile: "rust".into(),
            label: None,
            repository: "app".into(),
            run: "cargo build".into(),
            env: BTreeMap::new(),
            every_hours: Some(24),
            minutes: None,
        }],
        caches: vec![PlanCache {
            profile: "rust".into(),
            name: "deps".into(),
            paths: Vec::new(),
            key_files: Vec::new(),
            key_env: Vec::new(),
            kinds: vec!["build".into()],
            saved_by: Vec::new(),
            keyed: Some(KeyedCache {
                namespace: cache_key::namespace("rust", "deps"),
                key_files: Vec::new(),
                key_files_in: vec!["locks".into()],
                restore: Vec::new(),
                writer: Some("warm".into()),
                keep: None,
                budget: CacheBudget::First,
                key_toolchain: Vec::new(),
                max_bytes: None,
            }),
        }],
        tip: Ok(tip.into()),
        files: BTreeMap::from([(LOCK.to_string(), lock_sha.to_string())]),
        blobs_error: None,
        calls: Vec::new(),
    })
}

/// The key of the cache when the lock file has `lock_sha`.
fn key_of(lock_sha: &str) -> String {
    cache_key::key("rust", "deps", [(LOCK, lock_sha)])
}

fn key_set_of(lock_sha: &str) -> String {
    cache_key::key_set(&[key_of(lock_sha)])
}

fn entry(key: String) -> CacheEntry {
    CacheEntry {
        id: 7,
        key,
        git_ref: "refs/heads/main".into(),
        size_in_bytes: 10,
        created_at: "2027-01-15T08:00:00Z".into(),
        last_accessed_at: "2027-01-15T08:00:00Z".into(),
    }
}

fn at(seconds_ago: u64) -> String {
    chrono::DateTime::from_timestamp(i64::try_from(NOW - seconds_ago).unwrap(), 0)
        .unwrap()
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

/// A warm run of `rust` for the key set of `lock_sha`, started `seconds_ago`.
fn warm_run(lock_sha: &str, status: &str, seconds_ago: u64) -> RunInfo {
    RunInfo {
        created_at: at(seconds_ago),
        conclusion: (status == "completed").then(|| "success".to_string()),
        ..dt::run(&run_name("rust", &key_set_of(lock_sha)), status)
    }
}

/// A completed warm run for the key set of `lock_sha` that ended with `conclusion`.
fn concluded_run(lock_sha: &str, conclusion: &str, seconds_ago: u64) -> RunInfo {
    RunInfo {
        conclusion: Some(conclusion.into()),
        ..warm_run(lock_sha, "completed", seconds_ago)
    }
}

fn lane_run(name: &str, status: &str) -> RunInfo {
    RunInfo {
        created_at: at(60),
        ..dt::run(name, status)
    }
}

/// Queues the listings of one pass over the kinds `build` and `docs`: the lane files, the timer
/// (empty) and the warm file.
fn script_runs(forge: &FakeForge, lane: Vec<RunInfo>, warm: Result<Vec<RunInfo>, ForgeError>) {
    forge.push_runs_list(Ok(lane));
    forge.push_runs_list(Ok(Vec::new()));
    forge.push_runs_list(Ok(Vec::new()));
    forge.push_runs_list(warm);
}

/// A store with a passed verify of every file a warm pass uses.
fn verified_store(forge: &Arc<FakeForge>) -> FakeStore {
    let store = FakeStore::new(forge);
    let kinds = vec!["build".to_string(), "docs".to_string()];
    let fan_out = bongos_hosted_model::HostedSettings::default().caps.fan_out;
    let paths = verify_paths_for(&kinds, fan_out, true);
    let record = VerifyRecord {
        nonce: "n".into(),
        passed: true,
        checks: Vec::new(),
        hashes: paths
            .iter()
            .map(|path| {
                (
                    path.clone(),
                    header_hash(&dt::served()).unwrap().to_string(),
                )
            })
            .collect(),
        contents: paths
            .iter()
            .map(|path| (path.clone(), content_hash(&dt::served())))
            .collect(),
    };
    store.put(
        RecordKey::Hosted(VERIFY_RECORD.into()),
        &toml::to_string(&record).unwrap(),
    );
    store
}

fn record_tip(store: &FakeStore, tip: &str) {
    let record = PassRecord {
        at: NOW - 600,
        warm_tips: BTreeMap::from([("rust".to_string(), tip.to_string())]),
        ..PassRecord::default()
    };
    store.put(
        RecordKey::Hosted(PASS_RECORD.into()),
        &record.to_toml_string(),
    );
}

fn options(total: u32) -> PassOptions {
    let mut settings = settings(&[("build", 2), ("docs", 2)], true);
    settings.caps.total = total;
    PassOptions {
        now: NOW,
        ..dt::options(settings, &["build", "docs"])
    }
}

fn pass_with(
    store: &FakeStore,
    forge: &FakeForge,
    seams: &mut WarmSeams,
    work: &[(&str, usize)],
    opts: &PassOptions,
) -> PassReport {
    run_pass(store, forge, seams, &ready(work), opts).unwrap()
}

/// The dispatch calls of the warm file, as `profile` and `key` inputs.
fn warm_dispatches(forge: &FakeForge) -> Vec<Vec<String>> {
    dt::dispatch_calls(forge)
        .into_iter()
        .filter(|call| call.get(1).map(String::as_str) == Some(WARM_WORKFLOW))
        .collect()
}

fn lane_dispatches(forge: &FakeForge) -> usize {
    dt::dispatch_calls(forge)
        .iter()
        .filter(|call| call[1].starts_with("bongos-lane-"))
        .count()
}

fn calls_of(forge: &FakeForge, method: &str) -> usize {
    forge
        .calls()
        .iter()
        .filter(|call| call.method == method)
        .count()
}

fn warm_tips(store: &FakeStore) -> BTreeMap<String, String> {
    store.pass_record().unwrap().warm_tips
}

#[test]
fn a_key_file_commit_starts_one_warm_run_over_two_passes() {
    let forge = forge();
    forge.seed_cache(entry(key_of("old")));
    let store = verified_store(&forge);
    record_tip(&store, "tip-1");
    let mut seams = seams("tip-2", "new");
    let opts = options(4);

    // The lock file changed: its key has no entry.
    script_runs(
        &forge,
        Vec::new(),
        Ok(vec![warm_run("old", "completed", 2 * HOUR)]),
    );
    let report = pass_with(&store, &forge, &mut seams, &[], &opts);
    assert_eq!(
        warm_dispatches(&forge),
        [vec![
            "owner/project".to_string(),
            WARM_WORKFLOW.to_string(),
            "main".to_string(),
            "profile=rust".to_string(),
            format!("key={}", key_set_of("new")),
        ]]
    );
    assert!(
        report.text().contains("warm `rust`: started (key changed)"),
        "{}",
        report.text()
    );
    assert_eq!(warm_tips(&store)["rust"], "tip-2");

    // The run is live now: the next pass starts nothing and reads neither files nor entries.
    seams.0.calls.clear();
    let entries_before = calls_of(&forge, "caches_list");
    script_runs(
        &forge,
        Vec::new(),
        Ok(vec![
            warm_run("new", "in_progress", 60),
            warm_run("old", "completed", 2 * HOUR),
        ]),
    );
    pass_with(&store, &forge, &mut seams, &[], &opts);
    assert_eq!(warm_dispatches(&forge).len(), 1);
    assert!(seams.0.calls.is_empty(), "{:?}", seams.0.calls);
    assert_eq!(calls_of(&forge, "caches_list"), entries_before);

    // It finished and saved its entry: a pass with the recorded tip starts nothing either.
    forge.seed_cache(entry(key_of("new")));
    seams.0.calls.clear();
    script_runs(
        &forge,
        Vec::new(),
        Ok(vec![warm_run("new", "completed", HOUR)]),
    );
    pass_with(&store, &forge, &mut seams, &[], &opts);
    assert_eq!(warm_dispatches(&forge).len(), 1);
    assert_eq!(seams.0.calls, ["tip app"]);
}

#[test]
fn a_commit_that_leaves_the_keys_alone_starts_no_warm_run() {
    let forge = forge();
    forge.seed_cache(entry(key_of("same")));
    let store = verified_store(&forge);
    record_tip(&store, "tip-1");
    let mut seams = seams("tip-2", "same");
    script_runs(
        &forge,
        Vec::new(),
        Ok(vec![warm_run("same", "completed", 2 * HOUR)]),
    );
    pass_with(&store, &forge, &mut seams, &[], &options(4));
    assert!(warm_dispatches(&forge).is_empty());
    // The decision was complete: the new tip is recorded.
    assert_eq!(warm_tips(&store)["rust"], "tip-2");
    assert_eq!(seams.0.calls, ["tip app", "blob_shas app tip-2"]);
}

#[test]
fn an_unchanged_tip_with_no_due_timer_makes_no_contents_or_cache_call() {
    let forge = forge();
    let store = verified_store(&forge);
    record_tip(&store, "tip-1");
    let mut seams = seams("tip-1", "same");
    script_runs(
        &forge,
        Vec::new(),
        Ok(vec![warm_run("same", "completed", HOUR)]),
    );
    pass_with(&store, &forge, &mut seams, &[], &options(4));
    assert_eq!(seams.0.calls, ["tip app"]);
    assert_eq!(calls_of(&forge, "caches_list"), 0);
    // The one listing of the warm file is still made.
    assert_eq!(
        forge
            .calls()
            .iter()
            .filter(|call| call.method == "runs_list" && call.args[1] == WARM_WORKFLOW)
            .count(),
        1
    );
    assert!(warm_dispatches(&forge).is_empty());
    assert_eq!(warm_tips(&store)["rust"], "tip-1");
}

#[test]
fn the_first_use_starts_one_warm_run_for_first_warm() {
    let forge = forge();
    let store = verified_store(&forge);
    let mut seams = seams("tip-1", "lock");
    script_runs(&forge, Vec::new(), Ok(Vec::new()));
    let report = pass_with(&store, &forge, &mut seams, &[], &options(4));
    assert_eq!(warm_dispatches(&forge).len(), 1);
    assert!(
        report.text().contains("warm `rust`: started (first warm)"),
        "{}",
        report.text()
    );
    assert_eq!(warm_tips(&store)["rust"], "tip-1");
}

#[test]
fn a_live_warm_run_takes_a_job_from_the_lanes() {
    let forge = forge();
    let store = verified_store(&forge);
    let mut seams = seams("tip-1", "lock");
    script_runs(
        &forge,
        Vec::new(),
        Ok(vec![warm_run("lock", "in_progress", 60)]),
    );
    // Two kinds want work; the total of 2 less the warm run leaves one job.
    let report = pass_with(
        &store,
        &forge,
        &mut seams,
        &[("build", 2), ("docs", 2)],
        &options(2),
    );
    assert_eq!(report.plan.starts.len(), 1);
    assert_eq!(lane_dispatches(&forge), 1);
    assert!(warm_dispatches(&forge).is_empty());
}

#[test]
fn under_the_job_budget_a_live_warm_run_takes_a_job_from_the_lanes() {
    let forge = forge();
    let store = verified_store(&forge);
    let mut seams = seams("tip-1", "lock");
    script_runs(
        &forge,
        Vec::new(),
        Ok(vec![warm_run("lock", "in_progress", 60)]),
    );
    let mut settings = bongos_hosted_model::HostedSettings::parse(
        "schema = 1\n[caps]\nhosted_jobs = 3\nfan_room = 0\n",
    )
    .unwrap();
    settings.switches.dispatch = true;
    let opts = PassOptions {
        now: NOW,
        budget: true,
        ..dt::options(settings, &["build", "docs"])
    };
    // A budget of 3 less the warm run leaves two jobs for the four ready items.
    let report = pass_with(
        &store,
        &forge,
        &mut seams,
        &[("build", 2), ("docs", 2)],
        &opts,
    );
    assert_eq!(report.plan.starts.len(), 2, "{:?}", report.plan.starts);
    assert_eq!(lane_dispatches(&forge), 2);
    assert!(warm_dispatches(&forge).is_empty());
}

#[test]
fn a_live_lane_job_filling_the_total_starts_no_warm_run() {
    let forge = forge();
    let store = verified_store(&forge);
    let mut seams = seams("tip-1", "lock");
    script_runs(
        &forge,
        vec![lane_run("bongos build-1", "in_progress")],
        Ok(Vec::new()),
    );
    pass_with(&store, &forge, &mut seams, &[], &options(1));
    assert!(warm_dispatches(&forge).is_empty());
    // It was held back for a missing job, not decided: no tip is recorded.
    assert!(warm_tips(&store).is_empty());
}

#[test]
fn lanes_start_first_and_leave_the_warm_run_no_job() {
    let forge = forge();
    let store = verified_store(&forge);
    let mut seams = seams("tip-1", "lock");
    script_runs(&forge, Vec::new(), Ok(Vec::new()));
    let report = pass_with(&store, &forge, &mut seams, &[("build", 2)], &options(2));
    assert_eq!(report.plan.starts.len(), 2);
    assert!(warm_dispatches(&forge).is_empty());
}

#[test]
fn a_started_lane_leaves_one_job_for_a_warm_run() {
    let forge = forge();
    let store = verified_store(&forge);
    let mut seams = seams("tip-1", "lock");
    script_runs(&forge, Vec::new(), Ok(Vec::new()));
    pass_with(&store, &forge, &mut seams, &[("build", 1)], &options(2));
    assert_eq!(lane_dispatches(&forge), 1);
    assert_eq!(warm_dispatches(&forge).len(), 1);
}

#[test]
fn a_rate_limited_warm_listing_skips_the_decision_without_failing_the_pass() {
    let forge = forge();
    let store = verified_store(&forge);
    let mut seams = seams("tip-1", "lock");
    script_runs(
        &forge,
        Vec::new(),
        Err(ForgeError::RateLimited { resets_at: None }),
    );
    let report = pass_with(&store, &forge, &mut seams, &[("build", 1)], &options(1));
    assert_eq!(report.failure, None);
    assert!(seams.0.calls.is_empty());
    assert!(warm_dispatches(&forge).is_empty());
    // The lanes still start, with the total as it was.
    assert_eq!(lane_dispatches(&forge), 1);
    assert!(
        report
            .text()
            .contains("listing the runs of bongos-warm.yml"),
        "{}",
        report.text()
    );
    assert!(warm_tips(&store).is_empty());
}

#[test]
fn a_failed_warm_listing_starts_no_warm_run_and_keeps_the_total() {
    let forge = forge();
    let store = verified_store(&forge);
    let mut seams = seams("tip-1", "lock");
    script_runs(&forge, Vec::new(), Err(ForgeError::Other("boom".into())));
    let report = pass_with(&store, &forge, &mut seams, &[("build", 1)], &options(1));
    assert_eq!(report.failure, None);
    assert!(warm_dispatches(&forge).is_empty());
    assert_eq!(lane_dispatches(&forge), 1);
    assert!(report.text().contains("boom"), "{}", report.text());
    assert!(
        store
            .pass_record()
            .unwrap()
            .skipped
            .iter()
            .any(|line| line.contains("boom"))
    );
}

#[test]
fn a_failed_cache_list_starts_no_warm_run_and_records_no_tip() {
    let forge = forge();
    forge.fail_once("caches_list", ForgeError::Other("no cache list".into()));
    let store = verified_store(&forge);
    let mut seams = seams("tip-1", "lock");
    script_runs(&forge, Vec::new(), Ok(Vec::new()));
    let report = pass_with(&store, &forge, &mut seams, &[], &options(4));
    assert_eq!(report.failure, None);
    assert!(warm_dispatches(&forge).is_empty());
    assert!(report.text().contains("no cache list"), "{}", report.text());
    assert!(warm_tips(&store).is_empty());
}

#[test]
fn a_rate_limited_cache_list_skips_the_decision_without_failing_the_pass() {
    let forge = forge();
    forge.fail_once("caches_list", ForgeError::RateLimited { resets_at: None });
    let store = verified_store(&forge);
    let mut seams = seams("tip-1", "lock");
    script_runs(&forge, Vec::new(), Ok(Vec::new()));
    let report = pass_with(&store, &forge, &mut seams, &[("build", 1)], &options(4));
    assert_eq!(report.failure, None);
    assert!(warm_dispatches(&forge).is_empty());
    assert_eq!(lane_dispatches(&forge), 1);
    assert!(warm_tips(&store).is_empty());
}

#[test]
fn a_failed_tip_starts_no_warm_run_and_records_no_tip() {
    let forge = forge();
    let store = verified_store(&forge);
    let mut seams = seams("tip-1", "lock");
    seams.0.tip = Err("ls-remote failed".into());
    script_runs(&forge, Vec::new(), Ok(Vec::new()));
    let report = pass_with(&store, &forge, &mut seams, &[], &options(4));
    assert!(warm_dispatches(&forge).is_empty());
    assert!(
        report
            .text()
            .contains("cannot read the tip: ls-remote failed"),
        "{}",
        report.text()
    );
    assert_eq!(seams.0.calls, ["tip app"]);
    assert!(warm_tips(&store).is_empty());
}

#[test]
fn a_failed_key_file_read_starts_no_warm_run() {
    let forge = forge();
    let store = verified_store(&forge);
    let mut seams = seams("tip-1", "lock");
    seams.0.blobs_error = Some("contents API down".into());
    script_runs(&forge, Vec::new(), Ok(Vec::new()));
    let report = pass_with(&store, &forge, &mut seams, &[], &options(4));
    assert_eq!(report.failure, None);
    assert!(warm_dispatches(&forge).is_empty());
    assert!(
        report.text().contains("contents API down"),
        "{}",
        report.text()
    );
    assert_eq!(calls_of(&forge, "caches_list"), 0);
    assert!(warm_tips(&store).is_empty());
}

#[test]
fn a_missing_key_file_starts_nothing_and_says_the_key_error() {
    let forge = forge();
    let store = verified_store(&forge);
    let mut seams = seams("tip-1", "lock");
    seams.0.files.clear();
    script_runs(&forge, Vec::new(), Ok(Vec::new()));
    let report = pass_with(&store, &forge, &mut seams, &[], &options(4));
    assert!(warm_dispatches(&forge).is_empty());
    assert!(
        report
            .text()
            .contains("cache `deps`: key file `locks` is missing from the warm repository"),
        "{}",
        report.text()
    );
    assert!(warm_tips(&store).is_empty());
}

#[test]
fn a_failed_warm_dispatch_records_no_tip_and_the_pass_goes_on() {
    let forge = forge();
    forge.push_workflow_dispatch(Err(ForgeError::Other("dispatch refused".into())));
    let store = verified_store(&forge);
    let mut seams = seams("tip-1", "lock");
    script_runs(&forge, Vec::new(), Ok(Vec::new()));
    let report = pass_with(&store, &forge, &mut seams, &[("build", 1)], &options(4));
    assert_eq!(report.failure, None);
    assert_eq!(warm_dispatches(&forge).len(), 1);
    assert_eq!(lane_dispatches(&forge), 1);
    assert!(
        report
            .text()
            .contains("the dispatch failed: dispatch refused"),
        "{}",
        report.text()
    );
    assert!(warm_tips(&store).is_empty());
}

#[test]
fn report_only_decides_but_dispatches_nothing() {
    let forge = forge();
    let store = verified_store(&forge);
    let mut seams = seams("tip-1", "lock");
    script_runs(&forge, Vec::new(), Ok(Vec::new()));
    let opts = PassOptions {
        report_only: true,
        ..options(4)
    };
    let report = pass_with(&store, &forge, &mut seams, &[], &opts);
    assert!(dt::dispatch_calls(&forge).is_empty());
    assert!(store.swaps.borrow().is_empty());
    assert!(
        report
            .text()
            .contains("warm `rust`: would start (first warm)"),
        "{}",
        report.text()
    );
}

#[test]
fn a_pass_with_the_warm_file_unverified_starts_nothing() {
    let forge = forge();
    // Verified as before the warm file: the verify paths of the pass include the warm file now.
    let store = dt::verified_store(&forge, &["build", "docs"]);
    let mut seams = seams("tip-1", "lock");
    script_runs(&forge, Vec::new(), Ok(Vec::new()));
    let report = pass_with(&store, &forge, &mut seams, &[("build", 1)], &options(4));
    assert_eq!(
        report.plan.held,
        Some(bongos_hosted_model::dispatch::Hold::VerifyNotPassed)
    );
    assert!(warm_dispatches(&forge).is_empty());
    assert_eq!(lane_dispatches(&forge), 0);
}

#[test]
fn a_pass_without_the_warm_seam_is_as_before() {
    let forge = forge();
    let store = dt::verified_store(&forge, &["build", "docs"]);
    let opts = options(4);
    let report = dt::pass(&store, &forge, &ready(&[("build", 1)]), &opts).unwrap();
    // The lane files and the timer, and no listing of the warm file.
    assert_eq!(calls_of(&forge, "runs_list"), 3);
    assert!(
        forge
            .calls()
            .iter()
            .all(|call| call.method != "runs_list" || call.args[1] != WARM_WORKFLOW)
    );
    assert_eq!(lane_dispatches(&forge), 1);
    assert!(warm_dispatches(&forge).is_empty());
    let record = report.record.unwrap();
    assert!(record.warm_tips.is_empty());
    assert!(!record.to_toml_string().contains("warm_tips"));
}

#[test]
fn an_entry_of_any_toolchain_counts_as_present_but_other_files_or_namespaces_do_not() {
    let namespace = cache_key::namespace("rust", "deps");
    let key = key_of("sha-1");
    let tools = |version: &str| vec![("rustc --version".to_string(), version.to_string())];
    let under = |version: &str, lock_sha: &str| {
        cache_key::key_with_tools("rust", "deps", [(LOCK, lock_sha)], &tools(version))
    };
    // The same files under two toolchains, and under none.
    assert!(cache_key::same_files_any_toolchain(
        &namespace,
        &key,
        &under("one", "sha-1")
    ));
    assert!(cache_key::same_files_any_toolchain(
        &namespace,
        &key,
        &under("two", "sha-1")
    ));
    assert!(cache_key::same_files_any_toolchain(&namespace, &key, &key));
    // Other files, or another cache's namespace, do not count.
    assert!(!cache_key::same_files_any_toolchain(
        &namespace,
        &key,
        &under("one", "sha-2")
    ));
    let other = cache_key::key_with_tools("rust", "other", [(LOCK, "sha-1")], &tools("one"));
    assert!(!cache_key::same_files_any_toolchain(
        &namespace, &key, &other
    ));
}

#[test]
fn a_failed_warm_run_is_retried_after_ten_minutes_but_a_successful_one_is_not() {
    for (conclusion, dispatches) in [("failure", 1), ("success", 0)] {
        let forge = forge();
        forge.seed_cache(entry(key_of("old")));
        let store = verified_store(&forge);
        record_tip(&store, "tip-1");
        let mut seams = seams("tip-2", "new");
        script_runs(
            &forge,
            Vec::new(),
            Ok(vec![concluded_run("new", conclusion, 20 * 60)]),
        );
        pass_with(&store, &forge, &mut seams, &[], &options(4));
        assert_eq!(warm_dispatches(&forge).len(), dispatches, "{conclusion}");
    }
}

#[test]
fn a_failed_warm_run_is_retried_when_the_tip_is_unchanged_since_it_was_dispatched() {
    let forge = forge();
    forge.seed_cache(entry(key_of("old")));
    let store = verified_store(&forge);
    record_tip(&store, "tip-2");
    let mut seams = seams("tip-2", "new");
    script_runs(
        &forge,
        Vec::new(),
        Ok(vec![
            concluded_run("old", "success", 2 * 3600),
            concluded_run("new", "failure", 20 * 60),
        ]),
    );
    pass_with(&store, &forge, &mut seams, &[], &options(4));
    assert_eq!(warm_dispatches(&forge).len(), 1);
}
